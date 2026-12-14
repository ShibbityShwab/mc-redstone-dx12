//! Descriptor writes, samplers and the per-context transient view caches (W2, manifest C9 support).
//!
//! This module is the write side of [`crate::heap`]: the heaps and their slot allocators live there,
//! and everything that calls `CreateShaderResourceView` / `CreateUnorderedAccessView` /
//! `CreateRenderTargetView` / `CreateDepthStencilView` / `CreateSampler` lives here.
//!
//! | Type | Oracle | Contract |
//! |---|---|---|
//! | [`DescriptorWriter`] | `createTextureView` 1830, `pushDescriptors` 5250-5569, null tail 5498-5518 | one place that writes a descriptor into a heap slot |
//! | [`CbvSrvUavHeap`] | `allocSrvSlot` 326, `srvCpuHeap` mirror 1851-1900 | persistent SRV/UAV views, typed [`DescriptorSlot`] |
//! | [`SamplerHeap`] / [`Sampler`] | `allocSamplerSlot` 352, `createSampler` 1792 | 2048-slot hard cap (see [`crate::heap`]) |
//! | [`FrameViewAllocator`] | `frameRtvFor` 3088, `frameDsvFor` 3122 | per-context lazy RTV/DSV heaps + `(resource, mip)` cache — the **ERROR 538** fix |
//!
//! # The two descriptor-identity bugs this module encodes
//!
//! **ERROR 538 (transient RTV/DSV identity).** The oracle used one shared `gCtx.frameRtvHeap` with a
//! global slot counter; every `beginCommandList` reset that counter, so a second open context
//! overwrote descriptors the first had already cached, and `OMSetRenderTargets` executed against the
//! wrong resource (`dx12_device.cpp` 3085-3150). [`FrameViewAllocator`] owns its heaps and its slot
//! space, so there is no shared counter to reset; [`FrameViewKey`] is `(resource id, mip)`.
//!
//! **ERROR 690 (range without descriptors).** A pipeline's root signature appends a 1-descriptor
//! range for every reflected SRV/UAV register the Java binding table omits, and `pushDescriptors`
//! must write a matching NULL descriptor at the table tail in the same order
//! (`dx12_device.cpp:5266-5276`, `:5498-5518`). [`crate::heap::PushTableLayout`] produces that ordered
//! fill plan (real descriptors, then the NULL tail) and [`DescriptorWriter::write_null_srv`] /
//! [`DescriptorWriter::write_null_uav`] write it.
//!
//! **ERROR 654 (unreadable copy source).** A shader-visible heap is CPU write-only, so
//! `CopyDescriptorsSimple` may not read one as its source. The W2 `push_descriptors` texture path
//! copied out of the session's shader-visible heap and produced millions of ERROR 654s per session.
//! [`CbvSrvUavHeap`] now also owns the oracle's CPU mirror (`srvCpuHeap`, `:1851-1900`); each view
//! is written to both heaps, and [`TextureView::copy_source`] hands out a
//! [`CpuReadableDescriptor`] minted only by a non-shader-visible heap, which is what
//! [`DescriptorWriter::copy_from`] takes. The invalid copy has no safe spelling any more.
//!
//! The caller still owns the binding table; this layer owns the descriptor heap, the slot, and the
//! four `Create*View` calls.

#![allow(unsafe_code)] // Create*View / CreateSampler / CopyDescriptorsSimple.

use std::collections::HashMap;
use std::fmt;

use thiserror::Error;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_GPU_DESCRIPTOR_HANDLE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_SHADER_RESOURCE_VIEW_DESC_0, D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
    D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_UNORDERED_ACCESS_VIEW_DESC,
    D3D12_UNORDERED_ACCESS_VIEW_DESC_0, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN};

use redstone_diag::{Level, counter, diag, evidence};

use crate::contracts::{
    BufferDescription, ContractError, DescriptorKind, DescriptorRange, DescriptorSlot,
};
use crate::device::Device;
use crate::error::GpuError;
use crate::footprint::DxgiFormat;
use crate::heap::{
    CpuReadableDescriptor, DescriptorHeap, DescriptorHeapType, FrameSlotSpace, HeapError, HeapSlot,
    PushRing, PushTableLayout, SAMPLER_HEAP_SLOTS, SRV_CBV_UAV_HEAP_SLOTS, SlotAllocator,
    evidence_per_context_heap,
};
use crate::resource::{
    Buffer, BufferUsage, DsvViewDescription, GpuFormat, HeapKind, MapAccess, ResourceError,
    ResourceId, RtvViewDescription, SamplerDescription, SrvViewDescription, Texture,
    TextureDescription, TextureUsage, UavViewDescription,
};

/// A rejected descriptor operation.
#[derive(Debug, Error)]
pub enum DescriptorError {
    /// The heap or slot allocator rejected the operation.
    #[error(transparent)]
    Heap(#[from] HeapError),

    /// Resource creation or a view description rejected the request.
    #[error(transparent)]
    Resource(#[from] ResourceError),

    /// A contract type rejected the value.
    #[error(transparent)]
    Contract(#[from] ContractError),

    /// A D3D12 call failed.
    #[error("{context} failed: {source}")]
    Gpu {
        /// Static call-site label.
        context: &'static str,
        /// Underlying device error.
        #[source]
        source: GpuError,
    },

    /// A GPU descriptor handle was requested from a CPU-only heap.
    #[error("descriptor heap {kind} is not shader visible")]
    NotShaderVisible {
        /// Heap type.
        kind: DescriptorHeapType,
    },

    /// A lazily created per-context heap was missing after creation.
    #[error("per-context {kind} heap is missing")]
    MissingHeap {
        /// Heap type.
        kind: DescriptorHeapType,
    },

    /// The lease-gated probe's map round trip did not read back what it wrote.
    #[error(
        "resource probe map round trip mismatch at byte {index}: wrote {expected}, read {actual}"
    )]
    ProbeMismatch {
        /// Byte index of the first mismatch.
        index: usize,
        /// Byte the probe wrote.
        expected: u8,
        /// Byte the probe read back.
        actual: u8,
    },

    /// An acceleration-structure SRV was requested with a null GPU address.
    #[error("acceleration-structure SRV needs a non-zero GPU virtual address")]
    NullAccelerationStructure,

    /// A `push_descriptors` texture copy has no CPU-readable mirror to stage from.
    #[error(
        "texture view slot {slot:?} has no CPU-readable descriptor mirror; \
         create the SRV/UAV heap with a CPU mirror (ERROR 654 would otherwise be unavoidable)"
    )]
    MissingCpuMirror {
        /// The view's heap-local slot.
        slot: HeapSlot,
    },
}

impl DescriptorError {
    /// Wrap a device error with the failing call site.
    pub fn gpu(context: &'static str, source: GpuError) -> Self {
        Self::Gpu { context, source }
    }

    /// The raw HRESULT, when the error came from D3D12.
    pub fn hr(&self) -> Option<u32> {
        match self {
            Self::Gpu { source, .. } => source.hr(),
            Self::Heap(error) => error.hr(),
            Self::Resource(error) => error.hr(),
            Self::Contract(_)
            | Self::NotShaderVisible { .. }
            | Self::MissingHeap { .. }
            | Self::ProbeMismatch { .. }
            | Self::MissingCpuMirror { .. }
            | Self::NullAccelerationStructure => None,
        }
    }

    /// Whether the device was removed/hung/reset.
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::Gpu { source, .. } => source.is_device_lost(),
            Self::Heap(error) => error.is_device_lost(),
            Self::Resource(error) => error.is_device_lost(),
            Self::Contract(_)
            | Self::NotShaderVisible { .. }
            | Self::MissingHeap { .. }
            | Self::ProbeMismatch { .. }
            | Self::MissingCpuMirror { .. }
            | Self::NullAccelerationStructure => false,
        }
    }
}

/// Which kind of view a descriptor holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewKind {
    /// Shader resource view.
    Srv,
    /// Unordered access view.
    Uav,
    /// Render target view (transient, per context).
    Rtv,
    /// Depth-stencil view (transient, per context).
    Dsv,
}

impl ViewKind {
    /// The shader-visible descriptor kind, for heaps that only hold SRV/UAV.
    pub const fn descriptor_kind(self) -> Option<DescriptorKind> {
        match self {
            Self::Srv => Some(DescriptorKind::Srv),
            Self::Uav => Some(DescriptorKind::Uav),
            Self::Rtv | Self::Dsv => None,
        }
    }

    /// Lower-case name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Srv => "srv",
            Self::Uav => "uav",
            Self::Rtv => "rtv",
            Self::Dsv => "dsv",
        }
    }
}

impl fmt::Display for ViewKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Map a heap slot to the descriptor-table index the root signature uses.
///
/// A persistent descriptor heap *is* the table: it starts at offset 0 and every slot can be addressed
/// by a root-signature range. The mapping goes through [`DescriptorRange`] so a heap index can never be
/// passed where a table index is expected without crossing the contract type — the P2 bug class.
pub fn heap_slot_to_table_slot(
    kind: DescriptorKind,
    capacity: u32,
    slot: HeapSlot,
) -> Result<DescriptorSlot, ContractError> {
    let range = DescriptorRange::new(kind, 0, 0, capacity)?;
    range.slot(slot.index())
}

/// A persistent texture view living in the shader-visible heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureView {
    kind: ViewKind,
    slot: DescriptorSlot,
    heap_slot: HeapSlot,
    cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
    gpu: D3D12_GPU_DESCRIPTOR_HANDLE,
    copy_source: Option<CpuReadableDescriptor>,
    resource: ResourceId,
    format: DXGI_FORMAT,
}

impl TextureView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        kind: ViewKind,
        slot: DescriptorSlot,
        heap_slot: HeapSlot,
        cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
        gpu: D3D12_GPU_DESCRIPTOR_HANDLE,
        copy_source: Option<CpuReadableDescriptor>,
        resource: ResourceId,
        format: DXGI_FORMAT,
    ) -> Self {
        Self {
            kind,
            slot,
            heap_slot,
            cpu,
            gpu,
            copy_source,
            resource,
            format,
        }
    }

    /// SRV or UAV.
    pub const fn kind(&self) -> ViewKind {
        self.kind
    }

    /// Absolute descriptor-table index.
    pub const fn slot(&self) -> DescriptorSlot {
        self.slot
    }

    /// Heap-local index, used to return the slot.
    pub const fn heap_slot(&self) -> HeapSlot {
        self.heap_slot
    }

    /// CPU handle of the shader-visible slot.
    ///
    /// **Not a copy source.** A shader-visible heap is CPU write-only; reading it with
    /// `CopyDescriptorsSimple` is debug-layer ERROR 654. Use [`Self::copy_source`] for the
    /// `push_descriptors` staging copy.
    pub const fn cpu_handle(&self) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        self.cpu
    }

    /// The CPU-readable descriptor a `push_descriptors` copy stages this view from.
    ///
    /// This is the oracle's `CopyDescriptorsSimple` source (`dx12_device.cpp:5411`) taken from the
    /// `srvCpuHeap` mirror rather than from the shader-visible heap. `None` means the view's heap
    /// has no CPU mirror, so there is no legal copy source: a caller that needs one (the texture
    /// path of `push_descriptors`) must get a typed error, never fall back to
    /// [`Self::cpu_handle`] (which is ERROR 654).
    pub const fn copy_source(&self) -> Option<CpuReadableDescriptor> {
        self.copy_source
    }

    /// GPU handle for a root descriptor table.
    pub const fn gpu_handle(&self) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        self.gpu
    }

    /// The texture this view was created from.
    pub const fn resource(&self) -> ResourceId {
        self.resource
    }

    /// The view format.
    pub const fn format(&self) -> DXGI_FORMAT {
        self.format
    }
}

/// The `D3D12_SHADER_RESOURCE_VIEW_DESC` of a ray-tracing acceleration-structure SRV.
///
/// Pure, so the format/dimension/mapping contract is unit-testable without a device. A TLAS SRV
/// has `Format = UNKNOWN` and no resource argument: the acceleration structure's GPU virtual
/// address lives in `Anonymous.RaytracingAccelerationStructure.Location`.
pub fn acceleration_structure_srv_desc(location: u64) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                Location: location,
            },
        },
    }
}

/// Writes descriptors into one shader-visible CBV/SRV/UAV heap.
///
/// Also the primitive the W2 `draw_state` push filler needs: it iterates
/// [`PushTableLayout::writes`](crate::heap::PushTableLayout::writes) and calls the matching writer for
/// each entry, so the real descriptors and the NULL tail are written by the same code path.
pub struct DescriptorWriter<'a> {
    device: &'a Device,
    heap: &'a DescriptorHeap,
}

impl<'a> DescriptorWriter<'a> {
    /// A writer for `heap`.
    pub fn new(device: &'a Device, heap: &'a DescriptorHeap) -> Self {
        Self { device, heap }
    }

    /// The heap being written.
    pub const fn heap(&self) -> &'a DescriptorHeap {
        self.heap
    }

    /// Write a texture SRV at `slot`.
    pub fn write_texture_srv(
        &self,
        slot: HeapSlot,
        texture: &Texture,
        view: &SrvViewDescription,
    ) -> Result<(), DescriptorError> {
        let handle = self.cpu_handle(slot)?;
        let desc = view.to_d3d12();
        // SAFETY: the texture is alive and owned by the caller, the descriptor union is fully
        // initialised by `to_d3d12`, and `handle` is a slot of this live heap.
        unsafe {
            self.device
                .raw_device()
                .CreateShaderResourceView(texture.raw(), Some(&desc), handle)
        };
        counter!("gpu.descriptor.srv").inc();
        Ok(())
    }

    /// Write a texture UAV at `slot`.
    pub fn write_texture_uav(
        &self,
        slot: HeapSlot,
        texture: &Texture,
        view: &UavViewDescription,
    ) -> Result<(), DescriptorError> {
        let handle = self.cpu_handle(slot)?;
        let desc = view.to_d3d12();
        // SAFETY: as for `write_texture_srv`; a UAV has no counter resource here.
        unsafe {
            self.device.raw_device().CreateUnorderedAccessView(
                texture.raw(),
                None::<&ID3D12Resource>,
                Some(&desc),
                handle,
            )
        };
        counter!("gpu.descriptor.uav").inc();
        Ok(())
    }

    /// Write a buffer SRV (texel or structured) at `slot`.
    pub fn write_buffer_srv(
        &self,
        slot: HeapSlot,
        buffer: &Buffer,
        view: &SrvViewDescription,
    ) -> Result<(), DescriptorError> {
        let handle = self.cpu_handle(slot)?;
        let desc = view.to_d3d12();
        // SAFETY: the buffer is alive; `desc` is fully initialised; `handle` belongs to this heap.
        unsafe {
            self.device
                .raw_device()
                .CreateShaderResourceView(buffer.raw(), Some(&desc), handle)
        };
        counter!("gpu.descriptor.buffer_srv").inc();
        Ok(())
    }

    /// Write a structured-buffer UAV at `slot`.
    pub fn write_buffer_uav(
        &self,
        slot: HeapSlot,
        buffer: &Buffer,
        view: &UavViewDescription,
    ) -> Result<(), DescriptorError> {
        let handle = self.cpu_handle(slot)?;
        let desc = view.to_d3d12();
        // SAFETY: as for `write_buffer_srv`; the UAV has no counter resource.
        unsafe {
            self.device.raw_device().CreateUnorderedAccessView(
                buffer.raw(),
                None::<&ID3D12Resource>,
                Some(&desc),
                handle,
            )
        };
        counter!("gpu.descriptor.buffer_uav").inc();
        Ok(())
    }

    /// Write a ray-tracing acceleration-structure SRV at `slot`.
    ///
    /// This is the one SRV whose resource argument is `null`: a TLAS SRV carries the acceleration
    /// structure's GPU virtual address in the *view description*
    /// (`D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE`), so it cannot be expressed with
    /// the texture/buffer writers above even though it occupies an ordinary SRV slot.
    pub fn write_acceleration_structure_srv(
        &self,
        slot: HeapSlot,
        location: u64,
    ) -> Result<(), DescriptorError> {
        if location == 0 {
            return Err(DescriptorError::NullAccelerationStructure);
        }
        let handle = self.cpu_handle(slot)?;
        let description = acceleration_structure_srv_desc(location);
        // SAFETY: a TLAS SRV has no resource argument (the address is in the description); `handle`
        // is a live slot of this shader-visible CBV/SRV/UAV heap.
        unsafe {
            self.device.raw_device().CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&description),
                handle,
            )
        };
        counter!("gpu.descriptor.as_srv").inc();
        Ok(())
    }

    /// Write a NULL SRV (ERROR 690's reflected tail, `dx12_device.cpp:5502-5511`).
    ///
    /// A NULL descriptor is a legitimate binding: sampling it reads 0, `Load` returns 0. It is *not*
    /// an uninitialised slot — an uninitialised slot can hold another draw's descriptor.
    pub fn write_null_srv(&self, slot: HeapSlot) -> Result<(), DescriptorError> {
        let handle = self.cpu_handle(slot)?;
        let mut desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping:
                windows::Win32::Graphics::Direct3D12::D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0::default(),
        };
        desc.Anonymous.Texture2D = windows::Win32::Graphics::Direct3D12::D3D12_TEX2D_SRV {
            MostDetailedMip: 0,
            MipLevels: 1,
            PlaneSlice: 0,
            ResourceMinLODClamp: 0.0,
        };
        // SAFETY: a null resource is the documented way to write a NULL descriptor, and `handle` is a
        // live slot of this heap.
        unsafe {
            self.device.raw_device().CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&desc),
                handle,
            )
        };
        counter!("gpu.descriptor.null_srv").inc();
        Ok(())
    }

    /// Write a NULL UAV (ERROR 690's reflected tail, `dx12_device.cpp:5512-5518`).
    pub fn write_null_uav(&self, slot: HeapSlot) -> Result<(), DescriptorError> {
        let handle = self.cpu_handle(slot)?;
        let mut desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0::default(),
        };
        desc.Anonymous.Texture2D = windows::Win32::Graphics::Direct3D12::D3D12_TEX2D_UAV {
            MipSlice: 0,
            PlaneSlice: 0,
        };
        // SAFETY: as for `write_null_srv`.
        unsafe {
            self.device.raw_device().CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                handle,
            )
        };
        counter!("gpu.descriptor.null_uav").inc();
        Ok(())
    }

    /// Copy one descriptor from `source` into `slot` (`CopyDescriptorsSimple`, the oracle's
    /// `pushDescriptors` SRV path, `dx12_device.cpp:5411`).
    ///
    /// `source` is a [`CpuReadableDescriptor`], so it provably lives in a non-shader-visible heap.
    /// A shader-visible source is debug-layer ERROR 654 (millions per session in the W2 build), and
    /// the type system now rejects it.
    pub fn copy_from(
        &self,
        slot: HeapSlot,
        source: CpuReadableDescriptor,
    ) -> Result<(), DescriptorError> {
        let destination = self.cpu_handle(slot)?;
        // SAFETY: `source` is a live descriptor of a CPU-readable heap of the same type (the type
        // is minted only by `DescriptorHeap::cpu_readable_handle`); the destination slot belongs
        // to this heap.
        unsafe {
            self.device.raw_device().CopyDescriptorsSimple(
                1,
                destination,
                source.handle(),
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            )
        };
        counter!("gpu.descriptor.copied").inc();
        Ok(())
    }

    fn cpu_handle(&self, slot: HeapSlot) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, DescriptorError> {
        self.heap.cpu_handle(slot).map_err(DescriptorError::Heap)
    }
}

/// The persistent shader-visible SRV/UAV heap plus its slot allocator.
///
/// Every view is written twice: once into the shader-visible heap (GPU handles) and once into the
/// CPU mirror. The mirror is the oracle's `srvCpuHeap` (`dx12_device.cpp:1851-1860`), and it exists
/// because `pushDescriptors` stages descriptors with `CopyDescriptorsSimple`, whose source must be
/// readable by the CPU. A shader-visible heap is CPU write-only, so using it as the source is
/// debug-layer ERROR 654 — the W2 build did that for every textured draw.
///
/// [`Self::create`] (the shipped session heap) includes the mirror, so the safe copy source exists
/// wherever `push_descriptors` can run. [`Self::create_view_only`] is the explicit opt-out: its
/// views report no [`TextureView::copy_source`], and the push texture path fails with a typed error
/// instead of silently copying out of an unreadable heap.
#[derive(Debug)]
pub struct CbvSrvUavHeap {
    heap: DescriptorHeap,
    mirror: Option<DescriptorHeap>,
    slots: SlotAllocator,
}

impl CbvSrvUavHeap {
    /// Create the shipped 262,144-slot shader-visible heap **and** its CPU mirror.
    pub fn create(device: &Device) -> Result<Self, DescriptorError> {
        Self::create_with_slots(device, SRV_CBV_UAV_HEAP_SLOTS, true)
    }

    /// Create the shipped heap **without** a CPU mirror.
    ///
    /// A view from this heap has no `push_descriptors` copy source; that path reports
    /// `CommandError::UnreadableCopySource` instead of copying out of the shader-visible heap.
    pub fn create_view_only(device: &Device) -> Result<Self, DescriptorError> {
        Self::create_with_slots(device, SRV_CBV_UAV_HEAP_SLOTS, false)
    }

    /// Create a heap with an explicit slot count and optional CPU mirror.
    pub fn create_with_slots(
        device: &Device,
        slots: u32,
        with_mirror: bool,
    ) -> Result<Self, DescriptorError> {
        let heap = DescriptorHeap::create(device, DescriptorHeapType::CbvSrvUav, slots, true)?;
        let mirror = if with_mirror {
            Some(DescriptorHeap::create(
                device,
                DescriptorHeapType::CbvSrvUav,
                slots,
                false,
            )?)
        } else {
            None
        };
        let slots = SlotAllocator::new(DescriptorHeapType::CbvSrvUav, heap.slots())?;
        Ok(Self {
            heap,
            mirror,
            slots,
        })
    }

    /// The shader-visible heap.
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.heap
    }

    /// The CPU-only mirror, when one was requested.
    pub const fn cpu_mirror(&self) -> Option<&DescriptorHeap> {
        self.mirror.as_ref()
    }

    /// Total capacity.
    pub const fn capacity(&self) -> u32 {
        self.slots.capacity()
    }

    /// Slots currently handed out.
    pub const fn live(&self) -> u32 {
        self.slots.live()
    }

    /// Slots on the free list.
    pub fn free_count(&self) -> u32 {
        self.slots.free_count()
    }

    /// Allocate a slot for a view of `kind` and map it to a descriptor-table index.
    ///
    /// Returns both the contract [`DescriptorSlot`] (what a root signature range resolves to) and the
    /// heap-local [`HeapSlot`] (what releasing needs).
    fn allocate_pair(
        &mut self,
        kind: DescriptorKind,
    ) -> Result<(DescriptorSlot, HeapSlot), DescriptorError> {
        let heap_slot = self.slots.allocate()?;
        let slot = heap_slot_to_table_slot(kind, self.slots.capacity(), heap_slot)?;
        Ok((slot, heap_slot))
    }

    /// Allocate a descriptor-table slot for a view of `kind`.
    pub fn allocate(&mut self, kind: DescriptorKind) -> Result<DescriptorSlot, DescriptorError> {
        let (slot, _) = self.allocate_pair(kind)?;
        Ok(slot)
    }

    /// Return a heap slot to the free list.
    pub fn release_slot(&mut self, slot: HeapSlot) -> Result<(), DescriptorError> {
        self.slots.release(slot)?;
        Ok(())
    }

    /// Return a view's slot to the free list.
    pub fn release(&mut self, view: &TextureView) -> Result<(), DescriptorError> {
        self.release_slot(view.heap_slot())
    }

    /// The CPU-only mirror handle for `slot`, when a mirror exists.
    pub fn mirror_cpu_handle(
        &self,
        slot: HeapSlot,
    ) -> Option<Result<D3D12_CPU_DESCRIPTOR_HANDLE, HeapError>> {
        self.mirror.as_ref().map(|mirror| mirror.cpu_handle(slot))
    }

    /// Create a texture SRV and return its [`TextureView`].
    ///
    /// Writes the view into the shader-visible heap and, when present, into the CPU mirror at the same
    /// slot (the oracle created the same descriptor twice, `dx12_device.cpp:1898-1900`). The
    /// mirror copy is what [`TextureView::copy_source`] returns for `push_descriptors`.
    pub fn create_texture_srv(
        &mut self,
        device: &Device,
        texture: &Texture,
        base_mip: u32,
        mip_levels: u32,
    ) -> Result<TextureView, DescriptorError> {
        let description =
            SrvViewDescription::for_texture(texture.description(), base_mip, mip_levels)?;
        let (slot, heap_slot) = self.allocate_pair(DescriptorKind::Srv)?;
        let writer = DescriptorWriter::new(device, &self.heap);
        writer.write_texture_srv(heap_slot, texture, &description)?;
        if let Some(mirror) = &self.mirror {
            DescriptorWriter::new(device, mirror).write_texture_srv(
                heap_slot,
                texture,
                &description,
            )?;
        }
        let cpu = self.heap.cpu_handle(heap_slot)?;
        let gpu = self.heap.gpu_handle(heap_slot)?;
        let copy_source = self.copy_source(self.mirror.as_ref(), heap_slot)?;
        Ok(TextureView::new(
            ViewKind::Srv,
            slot,
            heap_slot,
            cpu,
            gpu,
            copy_source,
            texture.id(),
            description.format(),
        ))
    }

    /// Create a texture UAV and return its [`TextureView`].
    pub fn create_texture_uav(
        &mut self,
        device: &Device,
        texture: &Texture,
        mip: u32,
    ) -> Result<TextureView, DescriptorError> {
        let description = UavViewDescription::for_texture(texture.description(), mip)?;
        let (slot, heap_slot) = self.allocate_pair(DescriptorKind::Uav)?;
        let writer = DescriptorWriter::new(device, &self.heap);
        writer.write_texture_uav(heap_slot, texture, &description)?;
        if let Some(mirror) = &self.mirror {
            DescriptorWriter::new(device, mirror).write_texture_uav(
                heap_slot,
                texture,
                &description,
            )?;
        }
        let cpu = self.heap.cpu_handle(heap_slot)?;
        let gpu = self.heap.gpu_handle(heap_slot)?;
        let copy_source = self.copy_source(self.mirror.as_ref(), heap_slot)?;
        Ok(TextureView::new(
            ViewKind::Uav,
            slot,
            heap_slot,
            cpu,
            gpu,
            copy_source,
            texture.id(),
            description.format(),
        ))
    }

    /// The CPU-readable copy source for `slot`, when a mirror exists.
    fn copy_source(
        &self,
        mirror: Option<&DescriptorHeap>,
        slot: HeapSlot,
    ) -> Result<Option<CpuReadableDescriptor>, DescriptorError> {
        match mirror {
            Some(mirror) => Ok(Some(mirror.cpu_readable_handle(slot)?)),
            None => Ok(None),
        }
    }
}

/// A sampler descriptor in the sampler heap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampler {
    slot: HeapSlot,
    cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
    gpu: D3D12_GPU_DESCRIPTOR_HANDLE,
    description: SamplerDescription,
}

impl Sampler {
    /// Heap-local slot.
    pub const fn slot(&self) -> HeapSlot {
        self.slot
    }

    /// CPU handle.
    pub const fn cpu_handle(&self) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        self.cpu
    }

    /// GPU handle (for a root descriptor table).
    pub const fn gpu_handle(&self) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        self.gpu
    }

    /// The description the sampler was created from.
    pub const fn description(&self) -> &SamplerDescription {
        &self.description
    }
}

/// The shader-visible sampler heap plus its slot allocator.
///
/// Capacity is [`SAMPLER_HEAP_SLOTS`] = 2048, D3D12's hard maximum; the heap constructor refuses
/// anything larger (the 4096 crash, `dx12_device.cpp:271-274`).
#[derive(Debug)]
pub struct SamplerHeap {
    heap: DescriptorHeap,
    slots: SlotAllocator,
}

impl SamplerHeap {
    /// Create the sampler heap.
    pub fn create(device: &Device) -> Result<Self, DescriptorError> {
        let heap = DescriptorHeap::create(
            device,
            DescriptorHeapType::Sampler,
            SAMPLER_HEAP_SLOTS,
            true,
        )?;
        let slots = SlotAllocator::new(DescriptorHeapType::Sampler, heap.slots())?;
        Ok(Self { heap, slots })
    }

    /// The heap.
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.heap
    }

    /// Capacity.
    pub const fn capacity(&self) -> u32 {
        self.slots.capacity()
    }

    /// Slots handed out.
    pub const fn live(&self) -> u32 {
        self.slots.live()
    }

    /// Create a sampler and record it in the heap.
    ///
    /// `ID3D12Device::CreateSampler` returns `void` in the SDK, so there is no HRESULT to drop here:
    /// the oracle's "ignored `CreateSampler` return value" (`PORTING-MANIFEST-core.md` §4) is the API's
    /// shape, not a swallowed error. An invalid `D3D12_SAMPLER_DESC` is caught by the debug layer.
    pub fn create_sampler(
        &mut self,
        device: &Device,
        description: &SamplerDescription,
    ) -> Result<Sampler, DescriptorError> {
        let slot = self.slots.allocate()?;
        let cpu = self.heap.cpu_handle(slot)?;
        let gpu = self.heap.gpu_handle(slot)?;
        let desc = description.to_d3d12();
        // SAFETY: `desc` is a fully initialised D3D12_SAMPLER_DESC and `cpu` belongs to this live heap.
        unsafe { device.raw_device().CreateSampler(&desc, cpu) };
        counter!("gpu.sampler.created").inc();
        Ok(Sampler {
            slot,
            cpu,
            gpu,
            description: *description,
        })
    }

    /// Return a sampler's slot to the free list.
    pub fn release(&mut self, sampler: &Sampler) -> Result<(), DescriptorError> {
        self.slots.release(sampler.slot)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Per-context transient RTV/DSV views (ERROR 538 fix)
// ---------------------------------------------------------------------------

/// The identity of a transient RTV/DSV: `(resource, mip)`.
///
/// The oracle's `RtvDsvKey` was `(ID3D12Resource*, mip)` (`dx12_device.h:252-265`). A pointer can be
/// recycled after the resource is freed, so this key uses the monotonic [`ResourceId`] instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameViewKey {
    /// The resource.
    pub resource: ResourceId,
    /// The mip slice.
    pub mip: u32,
}

impl FrameViewKey {
    /// Key for `(resource, mip)`.
    pub const fn new(resource: ResourceId, mip: u32) -> Self {
        Self { resource, mip }
    }
}

/// What the frame-view allocator decided for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameViewPlan {
    /// A view for this `(resource, mip)` was already created in this list: reuse the handle.
    Hit(D3D12_CPU_DESCRIPTOR_HANDLE),
    /// Create the view at this slot, then call `commit_*`.
    Miss(HeapSlot),
}

/// Counters for [`FrameViewAllocator`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameViewStats {
    /// RTV views created in this list.
    pub rtv_views_created: u64,
    /// DSV views created in this list.
    pub dsv_views_created: u64,
    /// Lookups served from the cache.
    pub cache_hits: u64,
    /// RTV slots handed out in this list.
    pub rtv_slots_used: u32,
    /// DSV slots handed out in this list.
    pub dsv_slots_used: u32,
}

/// One command context's transient RTV/DSV views.
///
/// Each command context owns one of these. The heaps are created lazily on first use (most
/// one-shot contexts never bind an RTV/DSV, and 16384 RTV slots is 512 KiB), the slot counters reset
/// at [`Self::begin_list`], and the `(resource, mip)` caches are cleared at the same point — exactly
/// the lifecycle the oracle moved from a shared heap into `CommandContext`
/// (`dx12_device.cpp:2685-2689`, `:3085-3150`).
///
/// **There is no API to share a slot space between contexts.** That is the ERROR 538 fix expressed as
/// a type: two `FrameViewAllocator`s cannot observe each other's slots or caches.
#[derive(Debug, Default)]
pub struct FrameViewAllocator {
    rtv_heap: Option<DescriptorHeap>,
    dsv_heap: Option<DescriptorHeap>,
    space: FrameSlotSpace,
    rtv_cache: HashMap<FrameViewKey, D3D12_CPU_DESCRIPTOR_HANDLE>,
    dsv_cache: HashMap<FrameViewKey, D3D12_CPU_DESCRIPTOR_HANDLE>,
    stats: FrameViewStats,
}

impl FrameViewAllocator {
    /// A context with no heaps yet; both are created on first use.
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a new command list: invalidate every cached handle and reset the slot counters.
    pub fn begin_list(&mut self) {
        self.rtv_cache.clear();
        self.dsv_cache.clear();
        self.space.begin_list();
    }

    /// Whether the per-context RTV heap has been created.
    pub const fn rtv_heap_created(&self) -> bool {
        self.rtv_heap.is_some()
    }

    /// Whether the per-context DSV heap has been created.
    pub const fn dsv_heap_created(&self) -> bool {
        self.dsv_heap.is_some()
    }

    /// Counters for this list.
    pub const fn stats(&self) -> FrameViewStats {
        FrameViewStats {
            rtv_slots_used: self.space.rtv_used(),
            dsv_slots_used: self.space.dsv_used(),
            ..self.stats
        }
    }

    /// Look up an RTV for `key`, or reserve the slot to create one.
    pub fn plan_rtv(&mut self, key: FrameViewKey) -> Result<FrameViewPlan, DescriptorError> {
        if let Some(handle) = self.rtv_cache.get(&key) {
            self.stats.cache_hits += 1;
            return Ok(FrameViewPlan::Hit(*handle));
        }
        let slot = self.space.allocate_rtv()?;
        Ok(FrameViewPlan::Miss(slot))
    }

    /// Look up a DSV for `key`, or reserve the slot to create one.
    pub fn plan_dsv(&mut self, key: FrameViewKey) -> Result<FrameViewPlan, DescriptorError> {
        if let Some(handle) = self.dsv_cache.get(&key) {
            self.stats.cache_hits += 1;
            return Ok(FrameViewPlan::Hit(*handle));
        }
        let slot = self.space.allocate_dsv()?;
        Ok(FrameViewPlan::Miss(slot))
    }

    /// Record a created RTV for `key`.
    pub fn commit_rtv(&mut self, key: FrameViewKey, handle: D3D12_CPU_DESCRIPTOR_HANDLE) {
        self.rtv_cache.insert(key, handle);
        self.stats.rtv_views_created += 1;
    }

    /// Record a created DSV for `key`.
    pub fn commit_dsv(&mut self, key: FrameViewKey, handle: D3D12_CPU_DESCRIPTOR_HANDLE) {
        self.dsv_cache.insert(key, handle);
        self.stats.dsv_views_created += 1;
    }

    /// Get (creating on first use in this list) the RTV for `(texture, mip)`.
    ///
    /// A reserved slot is released with the list, so a failure after [`Self::plan_rtv`] (a bad mip,
    /// a heap-creation failure) only costs one slot until [`Self::begin_list`].
    pub fn rtv_for(
        &mut self,
        device: &Device,
        texture: &Texture,
        mip: u32,
    ) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, DescriptorError> {
        let key = FrameViewKey::new(texture.id(), mip);
        let slot = match self.plan_rtv(key)? {
            FrameViewPlan::Hit(handle) => return Ok(handle),
            FrameViewPlan::Miss(slot) => slot,
        };
        if self.rtv_heap.is_none() {
            let heap = DescriptorHeap::create(
                device,
                DescriptorHeapType::Rtv,
                crate::heap::PER_CONTEXT_RTV_SLOTS,
                false,
            )?;
            evidence_per_context_heap(DescriptorHeapType::Rtv, heap.slots());
            counter!("gpu.frame_view.rtv_heap.created").inc();
            self.rtv_heap = Some(heap);
        }
        let view = RtvViewDescription::for_texture(texture.description(), mip)?;
        let desc = view.to_d3d12();
        let handle = self
            .rtv_heap
            .as_ref()
            .ok_or(DescriptorError::MissingHeap {
                kind: DescriptorHeapType::Rtv,
            })?
            .cpu_handle(slot)?;
        // SAFETY: the texture is alive, `desc` is fully initialised, and `handle` is a slot of this
        // context's live RTV heap.
        unsafe {
            device
                .raw_device()
                .CreateRenderTargetView(texture.raw(), Some(&desc), handle)
        };
        self.commit_rtv(key, handle);
        diag!(
            Level::Debug,
            "[dx12-gpu] rtv {} -> {} mip={mip}",
            texture.debug_name(),
            slot
        );
        Ok(handle)
    }

    /// Get (creating on first use in this list) the DSV for `(texture, mip)`.
    pub fn dsv_for(
        &mut self,
        device: &Device,
        texture: &Texture,
        mip: u32,
    ) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, DescriptorError> {
        let key = FrameViewKey::new(texture.id(), mip);
        let slot = match self.plan_dsv(key)? {
            FrameViewPlan::Hit(handle) => return Ok(handle),
            FrameViewPlan::Miss(slot) => slot,
        };
        if self.dsv_heap.is_none() {
            let heap = DescriptorHeap::create(
                device,
                DescriptorHeapType::Dsv,
                crate::heap::PER_CONTEXT_DSV_SLOTS,
                false,
            )?;
            evidence_per_context_heap(DescriptorHeapType::Dsv, heap.slots());
            counter!("gpu.frame_view.dsv_heap.created").inc();
            self.dsv_heap = Some(heap);
        }
        let view = DsvViewDescription::for_texture(texture.description(), mip)?;
        let desc = view.to_d3d12();
        let handle = self
            .dsv_heap
            .as_ref()
            .ok_or(DescriptorError::MissingHeap {
                kind: DescriptorHeapType::Dsv,
            })?
            .cpu_handle(slot)?;
        // SAFETY: as for `rtv_for`, with the DSV api.
        unsafe {
            device
                .raw_device()
                .CreateDepthStencilView(texture.raw(), Some(&desc), handle)
        };
        self.commit_dsv(key, handle);
        diag!(
            Level::Debug,
            "[dx12-gpu] dsv {} -> {} mip={mip}",
            texture.debug_name(),
            slot
        );
        Ok(handle)
    }
}

// ---------------------------------------------------------------------------
// The lease-gated probe
// ---------------------------------------------------------------------------

/// The probe buffer's usage: `VERTEX | COPY | MAP_WRITE` = 42, the oracle self-test's
/// `createBuffer(32 | 8 | 2, 1024)` (`dx12_device.cpp:2015`).
///
/// It has **no** `MAP_READ` bit on purpose: the probe maps the buffer write-only and reads back
/// through the mapping it still holds, exactly like the oracle (`:2021-2026`). A `Read`/`ReadWrite`
/// map against this usage is rejected by `validate_map_range` — and by the oracle's own `mapBuffer`
/// usage gate — so the access and the usage must stay in step.
const PROBE_BUFFER_USAGE: u32 = BufferUsage::VERTEX | BufferUsage::COPY | BufferUsage::MAP_WRITE;

/// The probe buffer's declared byte span (the oracle's 1024).
const PROBE_BUFFER_BYTES: u64 = 1_024;

/// Fill byte for the probe's write/read round trip (the oracle's `0x5A`).
const PROBE_FILL: u8 = 0x5A;

/// Fill byte for the probe's first staged upload row, distinct from [`PROBE_FILL`] so the row write
/// and the padding can be told apart.
const PROBE_ROW_FILL: u8 = 0xA5;

/// Verify that every byte of a mapped range holds `expected`.
///
/// Split out of the probe so the reporting is CPU-testable: the first mismatching byte is named,
/// which turns a write-combined-memory or access-gate mistake into a diagnosable line.
fn verify_mapped_pattern(bytes: &[u8], expected: u8) -> Result<(), DescriptorError> {
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != expected {
            return Err(DescriptorError::ProbeMismatch {
                index,
                expected,
                actual: *byte,
            });
        }
    }
    Ok(())
}

/// The lease-gated resource/descriptor probe (the oracle's `runResourceSelfTest`, `dx12_device.cpp`
/// 2001-2070).
///
/// Creates a texture, a buffer, a depth texture, an SRV view, a sampler, a transient RTV and DSV, and
/// round-trips a mapped upload; then reserves a push-ring layout. It submits no GPU work, so it proves
/// object creation and descriptor writes only — the first `ExecuteCommandLists` belongs to W2 `cmd`.
///
/// The buffer round trip is the oracle's exactly: the buffer is created `VERTEX | COPY | MAP_WRITE`
/// (`32 | 8 | 2`, `dx12_device.cpp:2015`), mapped **write-only**, filled, verified *through the
/// mapping the probe still holds* (`:2021-2026`), then unmapped. A `MAP_READ`/`ReadWrite` map would be
/// rejected by [`validate_map_range`](crate::resource::validate_map_range) — and by the oracle's own
/// `mapBuffer` gate — because the usage has no `MAP_READ` bit.
///
/// Returns the one-line evidence report the `#[ignore]` test prints.
pub fn resource_layer_probe(device: &Device) -> Result<String, DescriptorError> {
    let rgba8 = GpuFormat::try_new(6)?;
    let depth32 = GpuFormat::try_new(51)?;

    // 1) texture: RGBA8, 64x64, TEXTURE_BINDING | RENDER_ATTACHMENT (oracle `4 | 8`, format 6).
    let color_description =
        TextureDescription::texture_2d(rgba8, 64, 64)?.with_usage(TextureUsage::RENDER_TARGET)?;
    let color = Texture::create(device, &color_description)?;
    // 2) depth texture: D32_FLOAT with a depth attachment (reverse-Z clear hint).
    let depth_description = TextureDescription::texture_2d(depth32, 64, 64)?
        .with_usage(TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT))?;
    let depth = Texture::create(device, &depth_description)?;
    // 3) buffer: VERTEX | COPY | MAP_WRITE, 1024 bytes (oracle `32 | 8 | 2`).
    let mut buffer = Buffer::create(
        device,
        BufferUsage::from_raw(PROBE_BUFFER_USAGE),
        BufferDescription::for_buffer(4, PROBE_BUFFER_BYTES)?,
    )?;
    // 4) write-only map + read-back through the same mapping (oracle self-test step 3): an UPLOAD
    // buffer's CPU memory is readable while mapped, so no second `Map` and no `MAP_READ` bit is
    // needed. `MapAccess::Read`/`ReadWrite` here would be rejected by design — see
    // `probe_buffer_usage_allows_the_map_access_it_requests`.
    {
        let mut range = buffer.map(MapAccess::Write, 0, PROBE_BUFFER_BYTES)?;
        range.fill(PROBE_FILL);
        verify_mapped_pattern(&range, PROBE_FILL)?;
    }
    buffer.unmap();
    // 4b) row-pitch upload path: 4x4 RGBA8 is 4 compact rows of 16 B staged at a 256 B pitch, which
    // is exactly the 1024-byte buffer. Only the 16 payload bytes of row 0 change.
    let upload_geometry = {
        let mut upload = buffer.map_upload(DxgiFormat::R8G8B8A8_UNORM, 4, 4)?;
        let rows = *upload.rows();
        upload.write_row(0, &[PROBE_ROW_FILL; 16])?;
        let bytes = upload.bytes_mut();
        verify_mapped_pattern(&bytes[0..16], PROBE_ROW_FILL)?;
        verify_mapped_pattern(&bytes[16..], PROBE_FILL)?;
        (rows.pitch(), rows.rows(), rows.byte_size())
    };
    buffer.unmap();

    // 5) SRV view + sampler in their heaps.
    let mut srv_heap = CbvSrvUavHeap::create_with_slots(device, 64, true)?;
    let view = srv_heap.create_texture_srv(device, &color, 0, 1)?;
    let mut samplers = SamplerHeap::create(device)?;
    let sampler =
        samplers.create_sampler(device, &SamplerDescription::from_java(0, 0, 1, 1, 4, 0.0))?;

    // 6) per-context transient views: two lookups of the same (resource, mip) create one descriptor.
    let mut views = FrameViewAllocator::new();
    views.begin_list();
    let rtv = views.rtv_for(device, &color, 0)?;
    let rtv_again = views.rtv_for(device, &color, 0)?;
    let dsv = views.dsv_for(device, &depth, 0)?;
    let view_stats = views.stats();

    // 7) push-ring layout math (no GPU call): one SRV + one reflected NULL tail.
    let mut ring = PushRing::oracle();
    ring.begin_frame(0);
    let layout = PushTableLayout::new(1, 0, 1, 0)?;
    let allocation = ring.reserve(&layout)?;

    let report = format!(
        "[dx12-gpu] resource probe ok: tex={} {}x{} mips={} srv={} sampler={} \
         rtv={:#x}/{:#x} dsv={:#x} views(rtv={},cache_hits={}) ring(section={} first={} total={}) \
         buffer(heap={} size={} stride={}) upload(pitch={} rows={} bytes={}) gpu_work=0",
        color.debug_name(),
        color.width(),
        color.height(),
        color.mip_levels(),
        view.slot().index(),
        sampler.slot(),
        rtv.ptr,
        rtv_again.ptr,
        dsv.ptr,
        view_stats.rtv_views_created,
        view_stats.cache_hits,
        allocation.section,
        allocation.first_slot(),
        allocation.total,
        buffer.heap(),
        buffer.size(),
        buffer.description().stride().get(),
        upload_geometry.0,
        upload_geometry.1,
        upload_geometry.2
    );
    // The probe's mechanism line: the file sink is the only place a post-mortem can see it.
    evidence(&report);
    debug_assert_eq!(
        rtv, rtv_again,
        "the (resource, mip) cache must return one handle"
    );
    debug_assert_eq!(buffer.heap(), HeapKind::Upload);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::PER_CONTEXT_RTV_SLOTS;

    fn handle(ptr: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr }
    }

    /// The CPU-side part of a view creation: reserve a slot, mint a handle, commit it.
    fn create_fake_rtv(
        allocator: &mut FrameViewAllocator,
        key: FrameViewKey,
    ) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, DescriptorError> {
        match allocator.plan_rtv(key)? {
            FrameViewPlan::Hit(handle) => Ok(handle),
            FrameViewPlan::Miss(slot) => {
                let handle = handle(0x1000 + slot.index() as usize * 32);
                allocator.commit_rtv(key, handle);
                Ok(handle)
            }
        }
    }

    #[test]
    fn frame_view_identity_is_resource_plus_mip() {
        let mut allocator = FrameViewAllocator::new();
        let resource = ResourceId::for_test(1);
        let other = ResourceId::for_test(2);
        let first = create_fake_rtv(&mut allocator, FrameViewKey::new(resource, 0)).expect("rtv");
        assert_eq!(first, handle(0x1000));

        // Same key is a cache hit, not a new descriptor.
        let again = create_fake_rtv(&mut allocator, FrameViewKey::new(resource, 0)).expect("rtv");
        assert_eq!(again, first);
        assert_eq!(allocator.stats().cache_hits, 1);
        assert_eq!(allocator.stats().rtv_views_created, 1);

        // A different mip is a different view.
        let mip1 = create_fake_rtv(&mut allocator, FrameViewKey::new(resource, 1)).expect("rtv");
        assert_eq!(mip1, handle(0x1020));
        // A different resource at the same mip is a different view too.
        let other0 = create_fake_rtv(&mut allocator, FrameViewKey::new(other, 0)).expect("rtv");
        assert_eq!(other0, handle(0x1040));
        assert_eq!(allocator.stats().rtv_views_created, 3);
        assert_eq!(allocator.stats().rtv_slots_used, 3);

        // The DSV cache is a separate identity space.
        assert!(matches!(
            allocator.plan_dsv(FrameViewKey::new(resource, 0)),
            Ok(FrameViewPlan::Miss(slot)) if slot.index() == 0
        ));
    }

    #[test]
    fn two_contexts_never_share_frame_view_slots() {
        // ERROR 538: with one shared heap + global counter, context B's begin reset the counter and
        // overwrote context A's cached descriptor. Two allocators have separate slot spaces.
        let mut context_a = FrameViewAllocator::new();
        let mut context_b = FrameViewAllocator::new();
        let resource = ResourceId::for_test(9);
        let key = FrameViewKey::new(resource, 0);

        let a_first = create_fake_rtv(&mut context_a, key).expect("rtv");
        let a_second = create_fake_rtv(&mut context_a, key).expect("rtv");
        assert_eq!(a_first, a_second, "context A must still hit its own cache");

        // B starts its own list: its slot 0 is free and does not disturb A.
        context_b.begin_list();
        let b_first = create_fake_rtv(&mut context_b, key).expect("rtv");
        assert_eq!(b_first, handle(0x1000), "B's slot 0 is its own");
        let a_third = create_fake_rtv(&mut context_a, key).expect("rtv");
        assert_eq!(a_third, a_first, "B's writes cannot invalidate A's cache");
        assert_eq!(context_a.stats().cache_hits, 2);
        assert_eq!(context_b.stats().cache_hits, 0);
    }

    #[test]
    fn begin_list_resets_slots_and_cache() {
        let mut allocator = FrameViewAllocator::new();
        let key = FrameViewKey::new(ResourceId::for_test(3), 0);
        let first = create_fake_rtv(&mut allocator, key).expect("rtv");
        assert_eq!(first, handle(0x1000));
        allocator.begin_list();
        assert_eq!(allocator.stats().rtv_slots_used, 0);
        // The next list re-creates the view at slot 0: the handle is reused, the driver call is not.
        let second = create_fake_rtv(&mut allocator, key).expect("rtv");
        assert_eq!(second, handle(0x1000));
        assert_eq!(allocator.stats().rtv_views_created, 2);
        assert_eq!(allocator.stats().cache_hits, 0);
    }

    #[test]
    fn frame_view_slots_are_capped_per_context() {
        // The shipped capacities come from the manifest (16384 RTV / 4096 DSV) and one context never
        // allocates a device object until a view is actually requested.
        let mut allocator = FrameViewAllocator::new();
        assert_eq!(allocator.stats().rtv_slots_used, 0);
        assert!(!allocator.rtv_heap_created());
        assert!(!allocator.dsv_heap_created());
        assert_eq!(PER_CONTEXT_RTV_SLOTS, 16_384);
        assert_eq!(crate::heap::PER_CONTEXT_DSV_SLOTS, 4_096);
        // A plan reserves a slot without touching the GPU; the exhaustion path is the pure slot
        // space's, exercised here at a small capacity.
        assert!(matches!(
            allocator.plan_rtv(FrameViewKey::new(ResourceId::for_test(4), 0)),
            Ok(FrameViewPlan::Miss(slot)) if slot.index() == 0
        ));
        let mut space = crate::heap::FrameSlotSpace::with_capacities(1, 1).expect("space");
        assert!(space.allocate_rtv().is_ok());
        assert!(matches!(
            space.allocate_rtv(),
            Err(HeapError::FrameViewExhausted { .. })
        ));
    }

    #[test]
    fn heap_slots_map_through_the_contract_range() {
        // The heap index is range-relative to a whole-heap `DescriptorRange`, so the mapping is the
        // contract's `table_offset + index`, not a second index type.
        let slot =
            heap_slot_to_table_slot(DescriptorKind::Srv, 64, HeapSlot::new(5)).expect("slot");
        assert_eq!(slot.index(), 5);
        let uav =
            heap_slot_to_table_slot(DescriptorKind::Uav, 64, HeapSlot::new(63)).expect("slot");
        assert_eq!(uav.index(), 63);
        // Out of range is an error, never a wrapped index.
        assert!(matches!(
            heap_slot_to_table_slot(DescriptorKind::Srv, 64, HeapSlot::new(64)),
            Err(ContractError::DescriptorIndexOutOfRange {
                index: 64,
                count: 64
            })
        ));
        assert!(matches!(
            heap_slot_to_table_slot(DescriptorKind::Srv, 0, HeapSlot::new(0)),
            Err(ContractError::ZeroDescriptorCount)
        ));
    }

    #[test]
    fn view_kinds_map_to_descriptor_kinds() {
        assert_eq!(ViewKind::Srv.descriptor_kind(), Some(DescriptorKind::Srv));
        assert_eq!(ViewKind::Uav.descriptor_kind(), Some(DescriptorKind::Uav));
        assert_eq!(ViewKind::Rtv.descriptor_kind(), None);
        assert_eq!(ViewKind::Dsv.descriptor_kind(), None);
        assert_eq!(ViewKind::Srv.name(), "srv");
    }

    #[test]
    fn descriptor_errors_keep_the_hr_of_the_wrapped_failure() {
        let error = DescriptorError::Gpu {
            context: "CreateShaderResourceView",
            source: GpuError::Hresult {
                context: "CreateShaderResourceView",
                hr: 0x8007_0057,
            },
        };
        assert_eq!(error.hr(), Some(0x8007_0057));
        assert!(!error.is_device_lost());
        assert!(error.to_string().contains("CreateShaderResourceView"));
        let heap = DescriptorError::Heap(HeapError::SamplerHeapTooLarge {
            requested: 4_096,
            max: 2_048,
        });
        assert_eq!(heap.hr(), None);
        assert!(heap.to_string().contains("2048"));
    }

    #[test]
    fn probe_buffer_usage_allows_the_map_access_it_requests() {
        // The incident this pins: the probe's buffer is usage 42 (`VERTEX | COPY | MAP_WRITE`) and
        // the probe originally mapped it `ReadWrite`, which `validate_map_range` rejects — exactly as
        // the oracle's `mapBuffer` would (`read && !(usage & 1)`). The probe now maps write-only and
        // reads back through the same mapping, so the access and the usage must stay in step.
        assert_eq!(PROBE_BUFFER_USAGE, 42);
        let usage = BufferUsage::from_raw(PROBE_BUFFER_USAGE);
        assert!(usage.map_write());
        assert!(!usage.map_read());
        assert_eq!(usage.heap_kind(), HeapKind::Upload);
        assert!(
            crate::resource::validate_map_range(
                usage,
                HeapKind::Upload,
                PROBE_BUFFER_BYTES,
                0,
                PROBE_BUFFER_BYTES,
                MapAccess::Write,
            )
            .is_ok(),
            "the probe's write-only map must be legal for usage 42"
        );
        assert!(matches!(
            crate::resource::validate_map_range(
                usage,
                HeapKind::Upload,
                PROBE_BUFFER_BYTES,
                0,
                PROBE_BUFFER_BYTES,
                MapAccess::ReadWrite,
            ),
            Err(ResourceError::MissingMapUsage {
                access: MapAccess::ReadWrite,
                needed: "MAP_READ",
                usage: 42
            })
        ));
        assert!(matches!(
            crate::resource::validate_map_range(
                usage,
                HeapKind::Upload,
                PROBE_BUFFER_BYTES,
                0,
                PROBE_BUFFER_BYTES,
                MapAccess::Read,
            ),
            Err(ResourceError::MissingMapUsage {
                needed: "MAP_READ",
                ..
            })
        ));
    }

    #[test]
    fn probe_pattern_check_reports_the_first_mismatched_byte() {
        let mut bytes = vec![PROBE_FILL; PROBE_BUFFER_BYTES as usize];
        assert!(verify_mapped_pattern(&bytes, PROBE_FILL).is_ok());
        assert!(verify_mapped_pattern(&[], PROBE_FILL).is_ok());
        bytes[1_023] = 0;
        match verify_mapped_pattern(&bytes, PROBE_FILL) {
            Err(DescriptorError::ProbeMismatch {
                index,
                expected,
                actual,
            }) => {
                assert_eq!(index, 1_023);
                assert_eq!(expected, PROBE_FILL);
                assert_eq!(actual, 0);
            }
            other => panic!("expected ProbeMismatch, got {other:?}"),
        }
    }

    #[test]
    #[ignore = "requires a D3D12 GPU and the factory GPU lease; never run under plain cargo test"]
    fn resource_layer_probe_requires_a_lease() {
        let device = crate::device::device_smoke_test().expect("device smoke probe");
        let report = resource_layer_probe(&device).expect("resource layer probe");
        assert!(
            report.contains("resource probe ok"),
            "unexpected report: {report}"
        );
        assert!(
            report.contains("upload(pitch=256 rows=4 bytes=1024)"),
            "the probe must exercise the row-pitch upload path: {report}"
        );
        assert!(
            report.contains("gpu_work=0"),
            "the probe must submit no GPU work"
        );
    }

    #[test]
    fn acceleration_structure_srv_is_a_tlas_srv_with_the_address_in_the_view() {
        let location = 0x0000_1234_5678_9ABC;
        let description = acceleration_structure_srv_desc(location);
        assert_eq!(
            description.Format,
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN
        );
        assert_eq!(
            description.ViewDimension,
            D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE
        );
        assert_eq!(
            description.Shader4ComponentMapping,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        );
        // SAFETY: the constructor writes exactly this union arm.
        let observed = unsafe {
            description
                .Anonymous
                .RaytracingAccelerationStructure
                .Location
        };
        assert_eq!(observed, location);
    }

    #[test]
    fn a_null_acceleration_structure_address_is_a_typed_error() {
        let error = DescriptorError::NullAccelerationStructure;
        assert_eq!(error.hr(), None);
        assert!(!error.is_device_lost());
        assert!(error.to_string().contains("non-zero GPU virtual address"));
    }
}
