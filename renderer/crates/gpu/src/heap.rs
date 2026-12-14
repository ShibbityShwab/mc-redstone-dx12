//! Descriptor heaps, slot allocators and the per-frame push ring (W2, manifest C9 support).
//!
//! This is the Rust form of the frozen oracle's descriptor-slot machinery:
//! `createHeap` / `allocSrvSlot` / `allocSamplerSlot` (`native/src/dx12_device.cpp:247-381`),
//! the per-context lazy RTV/DSV heaps (`dx12_device.h:357-377`, `dx12_device.cpp:3085-3150`,
//! the **ERROR 538 fix**) and `pushDescriptors`' draw-heap ring
//! (`dx12_device.cpp:5250-5519`). The contract sizes are quoted from
//! `renderer/docs/PORTING-MANIFEST-support.md` §2; the module keeps them as named constants so a
//! later "let us raise the sampler heap" edit has to argue with a test.
//!
//! Three kinds of state live here:
//!
//! 1. [`DescriptorHeap`] — one owned `ID3D12DescriptorHeap` plus its handle arithmetic. This is the
//!    only place that calls `CreateDescriptorHeap`, so the sampler hard cap and the shader-visible
//!    rules cannot be bypassed.
//! 2. [`SlotAllocator`] / [`FrameSlotSpace`] — the CPU slot bookkeeping (free list + bump pointer)
//!    that the oracle kept in `gNextSrv`/`gFreeSrvSlots` and in [`FrameSlotSpace`]'s per-context
//!    counters. Everything in this part is pure and unit-tested without a device.
//! 3. [`PushRing`] / [`PushTableLayout`] — the per-frame descriptor ring used by `pushDescriptors`,
//!    including the **extra-NULL-tail rule** (ERROR 690: a reflected SRV/UAV range the Java binding
//!    table does not cover must be filled with a NULL descriptor in lockstep, or the table tail
//!    points at another draw's descriptors).
//!
//! # Copy sources are typed (ERROR 654)
//!
//! A shader-visible heap is **CPU write-only**: the CPU writes descriptors into it, and it cannot be
//! read back. `ID3D12Device::CopyDescriptorsSimple` reads its source descriptors on the CPU, so a
//! shader-visible source is invalid and the debug layer reports ERROR 654
//! (`SrcDescriptorRangeStart points to a descriptor heap type that is CPU write only`). The W2
//! `push_descriptors` texture path did exactly that and produced millions of errors per session.
//! [`CpuReadableDescriptor`] is the fix as a type: only [`DescriptorHeap::cpu_readable_handle`] can
//! mint it, and that method rejects a shader-visible heap, so a copy source that the debug layer
//! rejects cannot be produced through the safe API.
//!
//! # Deliberately absent: a global frame RTV/DSV heap
//!
//! The oracle's `gCtx.frameRtvHeap`/`dsvHeap` (256 slots each, created at `:1361`/`:1363`) are the
//! vestigial shared frame heaps that caused ERROR 538: every `CommandContext` reset the *shared*
//! slot counter at `beginCommandList`, so one context's view overwrote a handle another open
//! context had already cached, and `OMSetRenderTargets` later bound the wrong resource. The
//! per-context heaps (`kCtxFrameRtvSlots = 16384`, `kCtxFrameDsvSlots = 4096`) replaced them, and
//! `PORTING-MANIFEST-core.md` §9 says to create *only* the per-context heaps. This module therefore
//! exposes no global frame-slot counter at all; [`FrameSlotSpace`] is instantiated per command
//! context (`gpu::descriptor::FrameViewAllocator`).

#![allow(unsafe_code)] // CreateDescriptorHeap / GetCPUDescriptorHandleForHeapStart / SetName.

use std::fmt;

use thiserror::Error;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_FLAGS,
    D3D12_DESCRIPTOR_HEAP_TYPE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
    D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, D3D12_GPU_DESCRIPTOR_HANDLE, ID3D12DescriptorHeap,
};
use windows::core::HSTRING;

use redstone_diag::{Level, counter, diag, evidence};

use crate::contracts::{DescriptorKind, DescriptorRange, UavRange};
use crate::device::Device;
use crate::error::{GpuError, hr_code};

// ---------------------------------------------------------------------------
// Contract sizes
// ---------------------------------------------------------------------------

/// Shader-visible CBV/SRV/UAV heap slots (`kSrvHeapSize`, `dx12_device.cpp:265`).
///
/// Raised from 4096 (then 65536) after resource-pack loading and atlas upload exhausted the heap
/// and the GUI went black; 262144 keeps ~4x headroom over the observed live view count.
pub const SRV_CBV_UAV_HEAP_SLOTS: u32 = 262_144;

/// Persistent RTV heap slots for surface back buffers (`kRtvHeapSize`, `dx12_device.cpp:266`).
pub const PERSISTENT_RTV_HEAP_SLOTS: u32 = 2_048;

/// Sampler heap slots. **D3D12's hard maximum is 2048 at every feature level**
/// (`kSamplerHeapSize`, `dx12_device.cpp:271-274`): 4096 made `CreateDescriptorHeap` fail, left a
/// half-initialised context and produced a null-heap AV in `createSampler`.
pub const SAMPLER_HEAP_SLOTS: u32 = 2_048;

/// The D3D12 sampler-descriptor cap; identical to [`SAMPLER_HEAP_SLOTS`] on purpose.
pub const SAMPLER_HEAP_HARD_MAX: u32 = 2_048;

/// CBV/SRV/UAV descriptor-heap cap at resource binding tier 1 (`D3D12_REQ_*`).
pub const CBV_SRV_UAV_HEAP_TIER1_MAX: u32 = 1_000_000;

/// Per-context RTV slots (`CommandContext::kCtxFrameRtvSlots`, `dx12_device.h:372`).
///
/// Must cover *every* `(resource, mip)` view a single command list binds. Resource loading opens one
/// render pass per animation-frame texture, so the observed RTTEX serial reached ~4000 in one list.
/// 16384 x 32 B = 512 KiB, and only contexts that actually bind an RTV create the heap.
pub const PER_CONTEXT_RTV_SLOTS: u32 = 16_384;

/// Per-context DSV slots (`CommandContext::kCtxFrameDsvSlots`, `dx12_device.h:373`).
pub const PER_CONTEXT_DSV_SLOTS: u32 = 4_096;

/// Sync half of one push-ring section (`kAsyncSyncRingReserve`, `dx12_async_descriptor.h:57`).
pub const PUSH_RING_SYNC_SLOTS: u32 = 131_072;

/// Async-worker half of one push-ring section (`kAsyncWorkerSlotsPerSection`,
/// `dx12_async_descriptor.h:62`). Reserved even when the async path is off, because the two halves
/// are carved out of the same section and must not overlap.
pub const PUSH_RING_WORKER_SLOTS: u32 = 24_576;

/// Slots in one push-ring section (`kDrawHeapPerFrame`, `dx12_device.cpp:286`).
pub const PUSH_RING_FRAME_SLOTS: u32 = PUSH_RING_SYNC_SLOTS + PUSH_RING_WORKER_SLOTS;

/// Sections in the push ring (`kDrawHeapSections`, `dx12_device.cpp:287`).
///
/// Four sections for three frames in flight: frame N+2 may rewrite the ring while the GPU still
/// reads frame N's descriptors, so two halves are not enough.
pub const PUSH_RING_SECTIONS: u32 = 4;

/// Total draw-heap slots (`kDrawHeapSize`, `dx12_device.cpp:288`).
pub const PUSH_RING_TOTAL_SLOTS: u64 = PUSH_RING_FRAME_SLOTS as u64 * PUSH_RING_SECTIONS as u64;

/// The oracle's `kFenceBlockedByOpenList` sentinel (`dx12_device.cpp:127`); re-exported here for
/// the lifetime helper in [`crate::resource`].
pub const FENCE_BLOCKED_BY_OPEN_LIST: u64 = u64::MAX;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A rejected descriptor-heap operation.
///
/// Variants carry the numbers a `[dx12-gpu]` diagnostic line needs; the exhaustion variants
/// reproduce the oracle's error text (`srv heap exhausted (next=… free=… pending=… openLists=…)`,
/// `dx12_device.cpp:342-346`) so existing triage notes still match.
#[derive(Debug, Error)]
pub enum HeapError {
    /// `CreateDescriptorHeap` failed.
    #[error("{context} failed: {source}")]
    Gpu {
        /// Static call-site label.
        context: &'static str,
        /// Underlying device error.
        #[source]
        source: GpuError,
    },

    /// A heap was requested with zero descriptors.
    #[error("{kind} heap needs a non-zero slot count")]
    ZeroHeapSlots {
        /// Heap type.
        kind: DescriptorHeapType,
    },

    /// A CBV/SRV/UAV or RTV/DSV heap exceeded the D3D12 cap for its type.
    #[error("{kind} heap requested {requested} slots; the D3D12 cap is {max}")]
    HeapTooLarge {
        /// Heap type.
        kind: DescriptorHeapType,
        /// Requested slot count.
        requested: u32,
        /// Largest legal slot count.
        max: u32,
    },

    /// A sampler heap exceeded D3D12's hard 2048-descriptor maximum.
    #[error(
        "sampler heap requested {requested} slots; D3D12's hard maximum is {max} (4096 made \
         CreateDescriptorHeap fail and left a half-initialised device, dx12_device.cpp:271-274)"
    )]
    SamplerHeapTooLarge {
        /// Requested slot count.
        requested: u32,
        /// `SAMPLER_HEAP_HARD_MAX`.
        max: u32,
    },

    /// A long-lived heap ran out of slots.
    #[error("{kind} heap exhausted (next={next} free={free} capacity={capacity})")]
    Exhausted {
        /// Heap type.
        kind: DescriptorHeapType,
        /// Bump high-water mark.
        next: u32,
        /// Number of slots on the free list.
        free: u32,
        /// Heap capacity.
        capacity: u32,
    },

    /// A per-context frame heap ran out of slots inside one command list.
    #[error(
        "frame {kind} heap exhausted: one command list bound more than {capacity} (resource, mip) views"
    )]
    FrameViewExhausted {
        /// Heap type (`rtv` or `dsv`).
        kind: DescriptorHeapType,
        /// Per-context capacity.
        capacity: u32,
    },

    /// A slot was released twice. Two views would then share one descriptor and one would silently
    /// overwrite the other (the ERROR 538 aliasing class).
    #[error("descriptor slot {slot} was released twice; the free list would hand it to two views")]
    DoubleRelease {
        /// Slot index.
        slot: u32,
    },

    /// A slot index was never handed out.
    #[error("descriptor slot {slot} is outside the allocated range (next={next})")]
    SlotOutOfRange {
        /// Slot index.
        slot: u32,
        /// Bump high-water mark.
        next: u32,
    },

    /// A GPU descriptor handle was requested from a CPU-only heap.
    #[error("descriptor heap {kind} is not shader visible; it has no GPU handle")]
    NotShaderVisible {
        /// Heap type.
        kind: DescriptorHeapType,
    },

    /// A descriptor handle was requested as a CPU-readable copy source from a shader-visible heap.
    ///
    /// A shader-visible heap is CPU write-only, so `CopyDescriptorsSimple` may not read it (the
    /// debug layer's ERROR 654). The caller must copy from a CPU (non-shader-visible) mirror
    /// instead; [`crate::descriptor::CbvSrvUavHeap`] owns one and hands out
    /// [`CpuReadableDescriptor`] handles for it.
    #[error(
        "descriptor heap {kind} is shader visible (CPU write-only); it cannot be a \
         CopyDescriptorsSimple source (debug-layer ERROR 654)"
    )]
    ShaderVisibleCopySource {
        /// Heap type.
        kind: DescriptorHeapType,
    },

    /// A push-ring section index was outside the configured ring.
    #[error("push ring has {sections} sections; section {section} is out of range")]
    PushRingSectionOutOfRange {
        /// Requested section.
        section: u32,
        /// Configured sections.
        sections: u32,
    },

    /// A push ring was configured with no sections or no slots.
    #[error("push ring needs at least one section")]
    ZeroPushRingSections,

    /// A push-ring section had no slots at all.
    #[error("push ring section needs at least one slot")]
    ZeroPushRingSlots,

    /// The ring's total slot count does not fit the `u32` absolute slot space.
    #[error(
        "push ring totals {slots} slots, which overflows the u32 absolute slot space (max {max})"
    )]
    PushRingTooLarge {
        /// Total slots requested.
        slots: u64,
        /// Largest representable total.
        max: u32,
    },

    /// The packed SRV+UAV layout overflowed a `u32` table offset.
    #[error(
        "descriptor table layout overflow: srv={srv} extra_srv={extra_srv} uav={uav} \
         extra_uav={extra_uav}"
    )]
    LayoutOverflow {
        /// Real SRV count.
        srv: u32,
        /// Reflected-only SRV ranges appended at the table tail.
        extra_srv: u32,
        /// Real UAV count.
        uav: u32,
        /// Reflected-only UAV ranges appended at the table tail.
        extra_uav: u32,
    },

    /// The push ring for this frame is exhausted.
    #[error(
        "pushDescriptors: draw descriptor heap exhausted for this frame (next={next} need={need} \
         cap={capacity} section={section} fence={fence})"
    )]
    PushRingExhausted {
        /// Slots already handed out in this section.
        next: u32,
        /// Slots the reservation needs (including the NULL tail).
        need: u32,
        /// Section capacity available to the sync path.
        capacity: u32,
        /// Ring section in use.
        section: u32,
        /// Queue fence value that selected the section.
        fence: u64,
    },
}

impl HeapError {
    /// Wrap a device error with the failing call site.
    pub fn gpu(context: &'static str, source: GpuError) -> Self {
        Self::Gpu { context, source }
    }

    /// The raw HRESULT, when the error came from D3D12.
    pub fn hr(&self) -> Option<u32> {
        match self {
            Self::Gpu { source, .. } => source.hr(),
            _ => None,
        }
    }

    /// Whether the device was removed/hung/reset.
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::Gpu { source, .. } => source.is_device_lost(),
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Heap types and budgets
// ---------------------------------------------------------------------------

/// A D3D12 descriptor heap type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DescriptorHeapType {
    /// CBV/SRV/UAV (the only type with a `DescriptorKind` in [`crate::contracts`]).
    CbvSrvUav,
    /// Sampler heap. Hard-capped at [`SAMPLER_HEAP_HARD_MAX`].
    Sampler,
    /// Render-target views. CPU-only; never shader visible.
    Rtv,
    /// Depth-stencil views. CPU-only; never shader visible.
    Dsv,
}

impl DescriptorHeapType {
    /// The `D3D12_DESCRIPTOR_HEAP_TYPE` value.
    pub const fn d3d12(self) -> D3D12_DESCRIPTOR_HEAP_TYPE {
        match self {
            Self::CbvSrvUav => D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            Self::Sampler => D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            Self::Rtv => D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            Self::Dsv => D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
        }
    }

    /// The oracle's short name, used verbatim in exhaustion messages so existing triage notes
    /// (`srv heap exhausted`, `dsv heap exhausted`) keep matching.
    pub const fn legacy_name(self) -> &'static str {
        match self {
            Self::CbvSrvUav => "srv",
            Self::Sampler => "sampler",
            Self::Rtv => "rtv",
            Self::Dsv => "dsv",
        }
    }

    /// The largest legal slot count for this heap type.
    pub const fn hard_cap(self) -> u32 {
        match self {
            Self::CbvSrvUav => CBV_SRV_UAV_HEAP_TIER1_MAX,
            Self::Sampler => SAMPLER_HEAP_HARD_MAX,
            // No documented D3D12 cap; the slot count is bounded by `u32` addressing.
            Self::Rtv | Self::Dsv => u32::MAX,
        }
    }

    /// Whether a heap of this type can be shader visible (`D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE`).
    pub const fn can_be_shader_visible(self) -> bool {
        matches!(self, Self::CbvSrvUav | Self::Sampler)
    }
}

impl fmt::Display for DescriptorHeapType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.legacy_name())
    }
}

/// Validate a descriptor-heap slot count against the D3D12 caps for `kind`.
pub fn validate_heap_slots(kind: DescriptorHeapType, slots: u32) -> Result<(), HeapError> {
    if slots == 0 {
        return Err(HeapError::ZeroHeapSlots { kind });
    }
    match kind {
        DescriptorHeapType::Sampler if slots > SAMPLER_HEAP_HARD_MAX => {
            return Err(HeapError::SamplerHeapTooLarge {
                requested: slots,
                max: SAMPLER_HEAP_HARD_MAX,
            });
        }
        DescriptorHeapType::CbvSrvUav if slots > CBV_SRV_UAV_HEAP_TIER1_MAX => {
            return Err(HeapError::HeapTooLarge {
                kind,
                requested: slots,
                max: CBV_SRV_UAV_HEAP_TIER1_MAX,
            });
        }
        _ => {}
    }
    Ok(())
}

/// The descriptor budgets this renderer ships with.
///
/// Every field is a contract size from `PORTING-MANIFEST-support.md` §2 and
/// `PORTING-MANIFEST-core.md` §2. There is deliberately **no** `frame_rtv`/`frame_dsv` field: those
/// were the shared heaps behind ERROR 538 and the manifest says to create only the per-context ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapBudget {
    /// Shader-visible CBV/SRV/UAV slots ([`SRV_CBV_UAV_HEAP_SLOTS`]).
    pub cbv_srv_uav: u32,
    /// Sampler slots ([`SAMPLER_HEAP_SLOTS`], hard-capped).
    pub sampler: u32,
    /// Persistent back-buffer RTV slots ([`PERSISTENT_RTV_HEAP_SLOTS`]).
    pub persistent_rtv: u32,
    /// RTV slots per command context ([`PER_CONTEXT_RTV_SLOTS`]).
    pub per_context_rtv: u32,
    /// DSV slots per command context ([`PER_CONTEXT_DSV_SLOTS`]).
    pub per_context_dsv: u32,
}

impl HeapBudget {
    /// The shipped budgets.
    pub const ORACLE: Self = Self {
        cbv_srv_uav: SRV_CBV_UAV_HEAP_SLOTS,
        sampler: SAMPLER_HEAP_SLOTS,
        persistent_rtv: PERSISTENT_RTV_HEAP_SLOTS,
        per_context_rtv: PER_CONTEXT_RTV_SLOTS,
        per_context_dsv: PER_CONTEXT_DSV_SLOTS,
    };

    /// Validate every budget against the D3D12 caps.
    pub fn validate(&self) -> Result<(), HeapError> {
        validate_heap_slots(DescriptorHeapType::CbvSrvUav, self.cbv_srv_uav)?;
        validate_heap_slots(DescriptorHeapType::Sampler, self.sampler)?;
        validate_heap_slots(DescriptorHeapType::Rtv, self.persistent_rtv)?;
        validate_heap_slots(DescriptorHeapType::Rtv, self.per_context_rtv)?;
        validate_heap_slots(DescriptorHeapType::Dsv, self.per_context_dsv)?;
        Ok(())
    }
}

impl Default for HeapBudget {
    fn default() -> Self {
        Self::ORACLE
    }
}

/// Size of one descriptor in a D3D12 heap on the target hardware.
///
/// `GetDescriptorHandleIncrementSize` is the authority; 32 B is what every Windows 10/11 D3D12
/// driver reports today. The live increment is read from the device in [`DescriptorHeap::create`]
/// and this constant is only used for budget arithmetic and test messages.
pub const DESCRIPTOR_BYTES: u64 = 32;

/// Largest slot count a [`SlotAllocator`] tracks in CPU memory.
///
/// The allocator keeps one occupancy flag per slot so a double release is rejected instead of
/// aliasing two views; that is 1 MiB at this bound. `Rtv`/`Dsv` heaps have no documented D3D12 cap,
/// so without this bound `SlotAllocator::new(Rtv, u32::MAX)` would try to allocate 4 GiB.
pub const SLOT_ALLOCATOR_MAX_SLOTS: u32 = 1_048_576;

// ---------------------------------------------------------------------------
// Descriptor heap
// ---------------------------------------------------------------------------

/// A heap-local descriptor index.
///
/// This is *not* [`crate::contracts::DescriptorSlot`]: that type is a descriptor-table index that
/// only a [`crate::contracts::DescriptorRange`] may mint, because the P2 incident was a raw local
/// index used as a table offset. A [`HeapSlot`] addresses one descriptor heap and is minted by
/// [`SlotAllocator`]; the descriptor layer converts it to a `DescriptorSlot` through the heap's own
/// range before handing it to a view-write API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeapSlot(u32);

impl HeapSlot {
    /// Build a slot index. Only allocators and tests should need this.
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    /// The raw heap index.
    pub const fn index(self) -> u32 {
        self.0
    }
}

impl fmt::Display for HeapSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// A CPU descriptor handle that is legal as a `CopyDescriptorsSimple` **source**.
///
/// `CopyDescriptorsSimple` reads the source descriptor on the CPU. A shader-visible heap is CPU
/// write-only, so reading one is debug-layer ERROR 654 — the W2 `push_descriptors` texture path did
/// that for every textured draw (millions of errors per session). The only constructor is
/// [`DescriptorHeap::cpu_readable_handle`], which requires a non-shader-visible heap: the copy
/// source is either a CPU mirror (`CbvSrvUavHeap`'s, the oracle's `srvCpuHeap`) or a heap the
/// caller created CPU-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuReadableDescriptor {
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
}

impl CpuReadableDescriptor {
    /// The raw handle to pass to `CopyDescriptorsSimple`.
    pub const fn handle(self) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        self.handle
    }
}

/// One owned `ID3D12DescriptorHeap` plus its handle arithmetic.
///
/// The only constructor validates the slot count against the D3D12 caps, so a 4096-slot sampler
/// heap (the half-initialised-device bug) cannot be created through this API.
#[derive(Debug)]
pub struct DescriptorHeap {
    heap: ID3D12DescriptorHeap,
    kind: DescriptorHeapType,
    slots: u32,
    increment: u32,
    /// Cached `GetCPUDescriptorHandleForHeapStart`, which never changes for a live heap.
    cpu_start: D3D12_CPU_DESCRIPTOR_HANDLE,
    /// Cached `GetGPUDescriptorHandleForHeapStart` for a shader-visible heap.
    gpu_start: D3D12_GPU_DESCRIPTOR_HANDLE,
    shader_visible: bool,
    debug_name: String,
}

impl DescriptorHeap {
    /// Create a heap with the shipped budget size for `kind`.
    pub fn create_default(
        device: &Device,
        kind: DescriptorHeapType,
        shader_visible: bool,
    ) -> Result<Self, HeapError> {
        let slots = match kind {
            DescriptorHeapType::CbvSrvUav => SRV_CBV_UAV_HEAP_SLOTS,
            DescriptorHeapType::Sampler => SAMPLER_HEAP_SLOTS,
            DescriptorHeapType::Rtv => PERSISTENT_RTV_HEAP_SLOTS,
            DescriptorHeapType::Dsv => PER_CONTEXT_DSV_SLOTS,
        };
        Self::create(device, kind, slots, shader_visible)
    }

    /// Create a heap with an explicit slot count.
    pub fn create(
        device: &Device,
        kind: DescriptorHeapType,
        slots: u32,
        shader_visible: bool,
    ) -> Result<Self, HeapError> {
        validate_heap_slots(kind, slots)?;
        if shader_visible && !kind.can_be_shader_visible() {
            return Err(HeapError::NotShaderVisible { kind });
        }
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind.d3d12(),
            NumDescriptors: slots,
            Flags: if shader_visible {
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
            } else {
                D3D12_DESCRIPTOR_HEAP_FLAGS(0)
            },
            NodeMask: 0,
        };
        // SAFETY: `desc` is fully initialised and the device is live; the returned interface is
        // owned by `Self` and released with the last reference.
        let heap: ID3D12DescriptorHeap = unsafe { device.raw_device().CreateDescriptorHeap(&desc) }
            .map_err(|error| {
                HeapError::gpu(
                    "CreateDescriptorHeap",
                    GpuError::hresult("CreateDescriptorHeap", &error),
                )
            })?;
        // SAFETY: the heap is live; GetDescriptorHandleIncrementSize takes no pointers.
        let increment = unsafe {
            device
                .raw_device()
                .GetDescriptorHandleIncrementSize(kind.d3d12())
        };
        // The heap-start handles are immutable for a live heap; fetching them once here turns the
        // per-descriptor handle arithmetic on the draw path into pure pointer math. The draw path
        // writes/copies several descriptors per draw, so a COM call per descriptor was measurable.
        // SAFETY: the heap is live; both getters return by value and take no pointers.
        let cpu_start = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        let gpu_start = if shader_visible {
            // SAFETY: as above; the GPU handle is only meaningful for a shader-visible heap.
            unsafe { heap.GetGPUDescriptorHandleForHeapStart() }
        } else {
            D3D12_GPU_DESCRIPTOR_HANDLE::default()
        };
        let debug_name = format!(
            "dx12-desc-heap type={} flags=0x{:x} count={}",
            kind.legacy_name(),
            if shader_visible { 1 } else { 0 },
            slots
        );
        // SAFETY: ID3D12DescriptorHeap derefs to ID3D12Object; SetName only copies the string.
        if let Err(error) = unsafe { heap.SetName(&HSTRING::from(debug_name.as_str())) } {
            diag!(
                Level::Debug,
                "[dx12-gpu] SetName({}) failed: HRESULT 0x{:08X}",
                debug_name,
                hr_code(&error)
            );
        }
        counter!("gpu.descriptor_heap.created").inc();
        diag!(
            Level::Debug,
            "[dx12-gpu] {debug_name} increment={increment}"
        );
        Ok(Self {
            heap,
            kind,
            slots,
            increment,
            cpu_start,
            gpu_start,
            shader_visible,
            debug_name,
        })
    }

    /// The raw heap, for the W2 command layer.
    pub fn raw(&self) -> &ID3D12DescriptorHeap {
        &self.heap
    }

    /// Heap type.
    pub const fn kind(&self) -> DescriptorHeapType {
        self.kind
    }

    /// Slot capacity.
    pub const fn slots(&self) -> u32 {
        self.slots
    }

    /// Descriptor increment reported by the device.
    pub const fn increment(&self) -> u32 {
        self.increment
    }

    /// Whether the heap was created with `D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE`.
    pub const fn shader_visible(&self) -> bool {
        self.shader_visible
    }

    /// The `ID3D12Object` debug name written at creation.
    pub fn debug_name(&self) -> &str {
        &self.debug_name
    }

    /// CPU handle for one slot.
    ///
    /// This is the handle every `Create*View`/`CreateSampler` call writes to. For a
    /// shader-visible heap it is **write-only** — use [`Self::cpu_readable_handle`] when the handle
    /// is a `CopyDescriptorsSimple` source (ERROR 654).
    pub fn cpu_handle(&self, slot: HeapSlot) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, HeapError> {
        if slot.index() >= self.slots {
            return Err(HeapError::SlotOutOfRange {
                slot: slot.index(),
                next: self.slots,
            });
        }
        let mut handle = self.cpu_start;
        handle.ptr += slot.index() as usize * self.increment as usize;
        Ok(handle)
    }

    /// CPU handle for one slot of a **non-shader-visible** heap, typed as a legal copy source.
    ///
    /// A shader-visible heap is CPU write-only, so `CopyDescriptorsSimple` must not read it: the
    /// debug layer reports ERROR 654 for it. This is the only constructor of
    /// [`CpuReadableDescriptor`], and it rejects a shader-visible heap, so the invalid copy cannot
    /// be expressed through the safe API.
    pub fn cpu_readable_handle(&self, slot: HeapSlot) -> Result<CpuReadableDescriptor, HeapError> {
        if self.shader_visible {
            return Err(HeapError::ShaderVisibleCopySource { kind: self.kind });
        }
        Ok(CpuReadableDescriptor {
            handle: self.cpu_handle(slot)?,
        })
    }

    /// GPU handle for one slot of a shader-visible heap.
    pub fn gpu_handle(&self, slot: HeapSlot) -> Result<D3D12_GPU_DESCRIPTOR_HANDLE, HeapError> {
        if !self.shader_visible {
            return Err(HeapError::NotShaderVisible { kind: self.kind });
        }
        if slot.index() >= self.slots {
            return Err(HeapError::SlotOutOfRange {
                slot: slot.index(),
                next: self.slots,
            });
        }
        let mut handle = self.gpu_start;
        handle.ptr += slot.index() as u64 * self.increment as u64;
        Ok(handle)
    }
}

// ---------------------------------------------------------------------------
// Slot allocators (pure)
// ---------------------------------------------------------------------------

/// A bump + free-list descriptor-slot allocator over one heap.
///
/// Mirrors the oracle's `gNextSrv`/`gFreeSrvSlots` (`dx12_device.cpp:302-368`) with two additions
/// that make the failure modes loud instead of silent:
///
/// * a double release is an error — the oracle's `std::vector` free list would hand the same slot
///   to two live views, so one view silently overwrote the other's descriptor;
/// * the exhaustion message carries `next/free/pending/openLists` exactly like the oracle's
///   `srv heap exhausted …` line, and the retry-after-flush decision stays with the caller (the
///   oracle flushed the pending-delete queue and retried when no list was open,
///   `dx12_device.cpp:334-338`).
#[derive(Debug)]
pub struct SlotAllocator {
    kind: DescriptorHeapType,
    capacity: u32,
    next: u32,
    free: Vec<u32>,
    in_use: Vec<bool>,
    live: u32,
}

impl SlotAllocator {
    /// Build an allocator for `capacity` slots.
    pub fn new(kind: DescriptorHeapType, capacity: u32) -> Result<Self, HeapError> {
        validate_heap_slots(kind, capacity)?;
        if capacity > SLOT_ALLOCATOR_MAX_SLOTS {
            return Err(HeapError::HeapTooLarge {
                kind,
                requested: capacity,
                max: SLOT_ALLOCATOR_MAX_SLOTS,
            });
        }
        Ok(Self {
            kind,
            capacity,
            next: 0,
            free: Vec::new(),
            in_use: vec![false; capacity as usize],
            live: 0,
        })
    }

    /// Allocator for a compile-time constant capacity.
    ///
    /// No validation: the caller's `const { assert!(…) }` proves the constant is a legal slot count,
    /// which is how [`FrameSlotSpace`] gets its capacities without a fallible `new`.
    fn fixed(kind: DescriptorHeapType, capacity: u32) -> Self {
        Self {
            kind,
            capacity,
            next: 0,
            free: Vec::new(),
            in_use: vec![false; capacity as usize],
            live: 0,
        }
    }

    /// Heap type this allocator fronts.
    pub const fn kind(&self) -> DescriptorHeapType {
        self.kind
    }

    /// Slot capacity.
    pub const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Bump high-water mark (the oracle's `gNextSrv`).
    pub const fn next(&self) -> u32 {
        self.next
    }

    /// Slots currently on the free list.
    pub fn free_count(&self) -> u32 {
        self.free.len() as u32
    }

    /// Slots currently handed out.
    pub const fn live(&self) -> u32 {
        self.live
    }

    /// Slots never handed out.
    pub const fn remaining(&self) -> u32 {
        self.capacity - self.next
    }

    /// Allocate a slot: free list first (LIFO, like the oracle), then the bump pointer.
    pub fn allocate(&mut self) -> Result<HeapSlot, HeapError> {
        if let Some(slot) = self.free.pop() {
            self.in_use[slot as usize] = true;
            self.live += 1;
            return Ok(HeapSlot(slot));
        }
        if self.next >= self.capacity {
            return Err(HeapError::Exhausted {
                kind: self.kind,
                next: self.next,
                free: self.free_count(),
                capacity: self.capacity,
            });
        }
        let slot = self.next;
        self.next += 1;
        self.in_use[slot as usize] = true;
        self.live += 1;
        Ok(HeapSlot(slot))
    }

    /// Return a slot to the free list.
    pub fn release(&mut self, slot: HeapSlot) -> Result<(), HeapError> {
        let index = slot.index();
        if index >= self.next {
            return Err(HeapError::SlotOutOfRange {
                slot: index,
                next: self.next,
            });
        }
        if !self.in_use[index as usize] {
            return Err(HeapError::DoubleRelease { slot: index });
        }
        self.in_use[index as usize] = false;
        self.free.push(index);
        self.live -= 1;
        Ok(())
    }

    /// Reset for a new per-frame heap (RTV/DSV transient slots, draw-ring section).
    ///
    /// Only legal at a fence-proven boundary; callers own that proof (see
    /// [`crate::descriptor::FrameViewAllocator::begin_list`]).
    pub fn reset(&mut self) {
        self.next = 0;
        self.free.clear();
        self.in_use.fill(false);
        self.live = 0;
    }

    /// The oracle's exhaustion line, with the deferred-delete bookkeeping the retry decision needs
    /// (`dx12_device.cpp:342-346`).
    pub fn exhaustion_message(&self, pending_deletes: usize, open_lists: usize) -> String {
        format!(
            "{} heap exhausted (next={} free={} pending={} openLists={})",
            self.kind.legacy_name(),
            self.next,
            self.free_count(),
            pending_deletes,
            open_lists
        )
    }
}

/// The per-context RTV/DSV slot space (ERROR 538 fix).
///
/// One of these belongs to exactly one command context. The oracle's replacements for the shared
/// `gNextFrameRtv`/`gNextFrameDsv` counters are `ctx->nextFrameRtv`/`nextDsv`, reset at
/// `beginCommandList` (`dx12_device.cpp:2685-2689`, `:3085-3149`); there is no process-wide frame
/// counter in this type's API.
#[derive(Debug)]
pub struct FrameSlotSpace {
    rtv: SlotAllocator,
    dsv: SlotAllocator,
}

impl FrameSlotSpace {
    /// Build the per-context slot space with the shipped capacities.
    pub fn new() -> Self {
        const {
            assert!(
                PER_CONTEXT_RTV_SLOTS > 0 && PER_CONTEXT_RTV_SLOTS <= SLOT_ALLOCATOR_MAX_SLOTS,
                "PER_CONTEXT_RTV_SLOTS must be a legal slot count"
            )
        };
        const {
            assert!(
                PER_CONTEXT_DSV_SLOTS > 0 && PER_CONTEXT_DSV_SLOTS <= SLOT_ALLOCATOR_MAX_SLOTS,
                "PER_CONTEXT_DSV_SLOTS must be a legal slot count"
            )
        };
        Self {
            rtv: SlotAllocator::fixed(DescriptorHeapType::Rtv, PER_CONTEXT_RTV_SLOTS),
            dsv: SlotAllocator::fixed(DescriptorHeapType::Dsv, PER_CONTEXT_DSV_SLOTS),
        }
    }

    /// Build a slot space with explicit capacities (tests, or a context that needs less).
    pub fn with_capacities(rtv: u32, dsv: u32) -> Result<Self, HeapError> {
        Ok(Self {
            rtv: SlotAllocator::new(DescriptorHeapType::Rtv, rtv)?,
            dsv: SlotAllocator::new(DescriptorHeapType::Dsv, dsv)?,
        })
    }

    /// Reset both slot counters for a new command list.
    pub fn begin_list(&mut self) {
        self.rtv.reset();
        self.dsv.reset();
    }

    /// Allocate one transient RTV slot.
    pub fn allocate_rtv(&mut self) -> Result<HeapSlot, HeapError> {
        self.rtv.allocate().map_err(|error| match error {
            HeapError::Exhausted { capacity, .. } => HeapError::FrameViewExhausted {
                kind: DescriptorHeapType::Rtv,
                capacity,
            },
            other => other,
        })
    }

    /// Allocate one transient DSV slot.
    pub fn allocate_dsv(&mut self) -> Result<HeapSlot, HeapError> {
        self.dsv.allocate().map_err(|error| match error {
            HeapError::Exhausted { capacity, .. } => HeapError::FrameViewExhausted {
                kind: DescriptorHeapType::Dsv,
                capacity,
            },
            other => other,
        })
    }

    /// RTV slots handed out in this list.
    pub const fn rtv_used(&self) -> u32 {
        self.rtv.next()
    }

    /// DSV slots handed out in this list.
    pub const fn dsv_used(&self) -> u32 {
        self.dsv.next()
    }

    /// RTV capacity.
    pub const fn rtv_capacity(&self) -> u32 {
        self.rtv.capacity()
    }

    /// DSV capacity.
    pub const fn dsv_capacity(&self) -> u32 {
        self.dsv.capacity()
    }
}

impl Default for FrameSlotSpace {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Push ring layout: the extra-NULL-tail rule (ERROR 690)
// ---------------------------------------------------------------------------

/// One descriptor write a `pushDescriptors` filler must perform, in table order.
///
/// The oracle's loop writes real descriptors and then the NULL tail in two separate passes
/// (`dx12_device.cpp:5498-5518`); this enum is the single ordered plan that replaces both passes so
/// "range without descriptors" cannot be expressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushWrite {
    /// Real SRV binding `index` of the caller's binding list, at `offset` in the reserved span.
    Srv {
        /// Index among the caller's SRV bindings, in binding order.
        index: u32,
        /// Offset inside the reserved span.
        offset: u32,
    },
    /// NULL SRV for a reflected register the binding list does not cover.
    NullSrv {
        /// Offset inside the reserved span.
        offset: u32,
    },
    /// Real UAV binding `index` of the caller's binding list.
    Uav {
        /// Index among the caller's UAV bindings, in binding order.
        index: u32,
        /// Offset inside the reserved span.
        offset: u32,
    },
    /// NULL UAV for a reflected register the binding list does not cover.
    NullUav {
        /// Offset inside the reserved span.
        offset: u32,
    },
}

impl PushWrite {
    /// Offset inside the reserved span.
    pub const fn offset(self) -> u32 {
        match self {
            Self::Srv { offset, .. }
            | Self::NullSrv { offset }
            | Self::Uav { offset, .. }
            | Self::NullUav { offset } => offset,
        }
    }

    /// Whether this write is one of the reflected-only NULL tail descriptors.
    pub const fn is_null(self) -> bool {
        matches!(self, Self::NullSrv { .. } | Self::NullUav { .. })
    }
}

/// The packed SRV-then-UAV layout of one `pushDescriptors` call, including the reflected NULL tail.
///
/// Order is the contract: `[real SRV | NULL SRV | real UAV | NULL UAV]`, which is exactly the order
/// `createGraphicsPipeline` appends its one-descriptor ranges in (`dx12_device.cpp:5266-5276`).
/// Reserving only `srv_count + uav_count` from the ring is the bug this type prevents: the tail is
/// part of [`PushTableLayout::total`], so a ring reservation cannot forget it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushTableLayout {
    srv_count: u32,
    extra_srv: u32,
    uav_count: u32,
    extra_uav: u32,
    null_srv_start: u32,
    uav_start: u32,
    null_uav_start: u32,
    total: u32,
}

impl PushTableLayout {
    /// Build the layout for `srv_count`/`uav_count` real bindings plus the pipeline's reflected
    /// `extra_srv`/`extra_uav` ranges.
    pub fn new(
        srv_count: u32,
        uav_count: u32,
        extra_srv: u32,
        extra_uav: u32,
    ) -> Result<Self, HeapError> {
        let overflow = || HeapError::LayoutOverflow {
            srv: srv_count,
            extra_srv,
            uav: uav_count,
            extra_uav,
        };
        let null_srv_start = srv_count;
        let uav_start = null_srv_start.checked_add(extra_srv).ok_or_else(overflow)?;
        let null_uav_start = uav_start.checked_add(uav_count).ok_or_else(overflow)?;
        let total = null_uav_start.checked_add(extra_uav).ok_or_else(overflow)?;
        Ok(Self {
            srv_count,
            extra_srv,
            uav_count,
            extra_uav,
            null_srv_start,
            uav_start,
            null_uav_start,
            total,
        })
    }

    /// Real SRV bindings.
    pub const fn srv_count(self) -> u32 {
        self.srv_count
    }

    /// Reflected-only SRV ranges.
    pub const fn extra_srv_count(self) -> u32 {
        self.extra_srv
    }

    /// Real UAV bindings.
    pub const fn uav_count(self) -> u32 {
        self.uav_count
    }

    /// Reflected-only UAV ranges.
    pub const fn extra_uav_count(self) -> u32 {
        self.extra_uav
    }

    /// Offset of the first NULL SRV (== `srv_count`).
    pub const fn null_srv_start(self) -> u32 {
        self.null_srv_start
    }

    /// Offset of the first UAV (== `srv_count + extra_srv`).
    pub const fn uav_start(self) -> u32 {
        self.uav_start
    }

    /// Offset of the first NULL UAV.
    pub const fn null_uav_start(self) -> u32 {
        self.null_uav_start
    }

    /// Total slots this call must reserve, **including** the NULL tail.
    pub const fn total(self) -> u32 {
        self.total
    }

    /// Number of NULL descriptors at the table tail.
    pub const fn null_tail_len(self) -> u32 {
        self.extra_srv + self.extra_uav
    }

    /// The SRV range a root signature must declare for this table, **NULL tail included**.
    ///
    /// Pairing this with [`Self::writes`] keeps the ERROR 690 pair in lockstep: the range covers
    /// `srv_count + extra_srv` descriptors and the filler writes exactly that many slots. `None` when
    /// there is no SRV binding at all (a zero-count range is illegal in D3D12).
    pub fn srv_range(self) -> Option<DescriptorRange> {
        let count = self.srv_count + self.extra_srv;
        if count == 0 {
            return None;
        }
        DescriptorRange::new(DescriptorKind::Srv, 0, 0, count).ok()
    }

    /// The UAV range a root signature must declare for this table, **NULL tail included**.
    pub fn uav_range(self) -> Option<UavRange> {
        let count = self.uav_count + self.extra_uav;
        if count == 0 {
            return None;
        }
        UavRange::new(self.uav_start, count).ok()
    }

    /// Whether the call writes nothing at all.
    pub const fn is_empty(self) -> bool {
        self.total == 0
    }

    /// The ordered fill plan. Length always equals [`Self::total`].
    pub fn writes(self) -> Vec<PushWrite> {
        let mut writes = Vec::with_capacity(self.total as usize);
        for index in 0..self.srv_count {
            writes.push(PushWrite::Srv {
                index,
                offset: index,
            });
        }
        for offset in self.null_srv_start..self.null_srv_start + self.extra_srv {
            writes.push(PushWrite::NullSrv { offset });
        }
        for index in 0..self.uav_count {
            writes.push(PushWrite::Uav {
                index,
                offset: self.uav_start + index,
            });
        }
        for offset in self.null_uav_start..self.null_uav_start + self.extra_uav {
            writes.push(PushWrite::NullUav { offset });
        }
        writes
    }
}

// ---------------------------------------------------------------------------
// Push ring
// ---------------------------------------------------------------------------

/// Slot partition of the draw/descriptor ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushRingConfig {
    /// Slots reserved for the synchronous push path in each section.
    pub sync_slots: u32,
    /// Slots reserved for async worker partitions in each section.
    pub worker_slots: u32,
    /// Number of ring sections (frames in flight + one).
    pub sections: u32,
}

impl PushRingConfig {
    /// The shipped ring: 4 sections x (131072 sync + 24576 worker).
    pub const ORACLE: Self = Self {
        sync_slots: PUSH_RING_SYNC_SLOTS,
        worker_slots: PUSH_RING_WORKER_SLOTS,
        sections: PUSH_RING_SECTIONS,
    };

    /// Slots in one section.
    pub const fn frame_slots(&self) -> u32 {
        self.sync_slots + self.worker_slots
    }

    /// Slots in the whole ring.
    pub const fn total_slots(&self) -> u64 {
        self.frame_slots() as u64 * self.sections as u64
    }

    /// Slots the sync push path may use inside its section.
    ///
    /// The oracle's `syncRingCapacity()`: when the async partition is enabled the sync path owns only
    /// the leading `syncRingReserve` slots; otherwise it owns the whole section.
    pub const fn sync_capacity(&self) -> u32 {
        if self.sync_slots > 0 {
            self.sync_slots
        } else {
            self.frame_slots()
        }
    }

    /// Validate the partition.
    pub fn validate(&self) -> Result<(), HeapError> {
        if self.sections == 0 {
            return Err(HeapError::ZeroPushRingSections);
        }
        if self.frame_slots() == 0 {
            return Err(HeapError::ZeroPushRingSlots);
        }
        // `PushAllocation::slot` computes `section_base + offset` in u32, so the whole ring must fit.
        if self.total_slots() > u64::from(u32::MAX) {
            return Err(HeapError::PushRingTooLarge {
                slots: self.total_slots(),
                max: u32::MAX,
            });
        }
        Ok(())
    }
}

impl Default for PushRingConfig {
    fn default() -> Self {
        Self::ORACLE
    }
}

/// One reservation inside a ring section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushAllocation {
    /// Section the reservation lives in.
    pub section: u32,
    /// Absolute slot of the section start in the whole ring.
    pub section_base: u32,
    /// Offset of the reservation inside the section.
    pub offset: u32,
    /// Slots reserved (including the NULL tail).
    pub total: u32,
}

impl PushAllocation {
    /// Absolute ring slot for `relative` offset inside the reservation.
    pub fn slot(&self, relative: u32) -> Option<u32> {
        if relative >= self.total {
            return None;
        }
        Some(self.section_base + self.offset + relative)
    }

    /// Absolute ring slot of the reservation start.
    pub const fn first_slot(&self) -> u32 {
        self.section_base + self.offset
    }
}

/// The per-frame descriptor ring used by `pushDescriptors`.
///
/// The section is chosen by the queue fence value (`fenceValue % sections`), every reservation is
/// bump-allocated inside that section, and a reservation that would cross the section's sync
/// capacity is a hard error carrying the oracle's `next/need/cap/section/fence` profile
/// (`dx12_device.cpp:5277-5286`) — never a silent wrap, which would let frame N+2 overwrite
/// descriptors the GPU is still reading for frame N.
#[derive(Debug)]
pub struct PushRing {
    config: PushRingConfig,
    section: u32,
    section_base: u32,
    next_slot: u32,
    fence_value: u64,
}

impl PushRing {
    /// Build a ring. Starts in section 0 with no slots handed out.
    pub fn new(config: PushRingConfig) -> Result<Self, HeapError> {
        config.validate()?;
        Ok(Self {
            config,
            section: 0,
            section_base: 0,
            next_slot: 0,
            fence_value: 0,
        })
    }

    /// The shipped ring.
    pub fn oracle() -> Self {
        Self {
            config: PushRingConfig::ORACLE,
            section: 0,
            section_base: 0,
            next_slot: 0,
            fence_value: 0,
        }
    }

    /// Ring partition.
    pub const fn config(&self) -> PushRingConfig {
        self.config
    }

    /// Current section.
    pub const fn section(&self) -> u32 {
        self.section
    }

    /// Absolute slot of the current section start.
    pub const fn section_base(&self) -> u32 {
        self.section_base
    }

    /// Slots handed out in the current section.
    pub const fn slots_used(&self) -> u32 {
        self.next_slot
    }

    /// Slots left for the sync path in the current section.
    pub const fn slots_remaining(&self) -> u32 {
        self.config.sync_capacity() - self.next_slot
    }

    /// Select the section for `fence_value` and reset the bump pointer.
    ///
    /// The oracle does this in `beginCommandList`: `drawHeapSlotBase` is derived from the fence slot
    /// and `nextDrawSlot` is zeroed (`dx12_device.cpp:2685-2689`).
    pub fn begin_frame(&mut self, fence_value: u64) {
        self.fence_value = fence_value;
        self.section = (fence_value % u64::from(self.config.sections)) as u32;
        self.section_base = self.section * self.config.frame_slots();
        self.next_slot = 0;
    }

    /// Reserve `layout.total()` slots in the current section.
    ///
    /// A zero-size layout reserves nothing and succeeds, exactly like the oracle's early return
    /// (`dx12_device.cpp:5276`).
    pub fn reserve(&mut self, layout: &PushTableLayout) -> Result<PushAllocation, HeapError> {
        let need = layout.total();
        if need == 0 {
            return Ok(PushAllocation {
                section: self.section,
                section_base: self.section_base,
                offset: self.next_slot,
                total: 0,
            });
        }
        let capacity = self.config.sync_capacity();
        // `need` is a `u32` the caller controls, so the sum must be checked: a crafted layout with a
        // huge `total()` must be an error, not a debug panic or a release-mode wrap.
        let exhausted = match self.next_slot.checked_add(need) {
            Some(end) if end <= capacity => None,
            _ => Some(HeapError::PushRingExhausted {
                next: self.next_slot,
                need,
                capacity,
                section: self.section,
                fence: self.fence_value,
            }),
        };
        if let Some(error) = exhausted {
            return Err(error);
        }
        let allocation = PushAllocation {
            section: self.section,
            section_base: self.section_base,
            offset: self.next_slot,
            total: need,
        };
        self.next_slot += need;
        Ok(allocation)
    }
}

// ---------------------------------------------------------------------------
// Evidence helpers
// ---------------------------------------------------------------------------

/// Emit the one-time heap/exhaustion evidence lines a W2 context needs.
///
/// The oracle logged the per-context heap creation once per context
/// (`dx12_device.cpp:3103-3105`, `:3134-3136`); call this from the code that lazily creates a
/// per-context heap so the "538 fix: was one shared heap + global slot counter" line survives the
/// port verbatim.
pub fn evidence_per_context_heap(kind: DescriptorHeapType, slots: u32) {
    evidence(format!(
        "[dx12-gpu] per-ctx frame {} heap created slots={} (538 fix: was one shared heap + \
         global slot counter)",
        kind.legacy_name().to_uppercase(),
        slots
    ));
}

/// Count and log one descriptor-heap allocation failure.
pub fn note_heap_exhaustion(error: &HeapError) {
    counter!("gpu.descriptor_heap.exhausted").inc();
    diag!(Level::Warn, "[dx12-gpu] {error}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_budgets_match_the_manifest_sizes() {
        let budget = HeapBudget::ORACLE;
        assert_eq!(budget.cbv_srv_uav, 262_144);
        assert_eq!(budget.sampler, 2_048);
        assert_eq!(budget.persistent_rtv, 2_048);
        assert_eq!(budget.per_context_rtv, 16_384);
        assert_eq!(budget.per_context_dsv, 4_096);
        assert!(budget.validate().is_ok());
        assert_eq!(HeapBudget::default(), budget);
    }

    #[test]
    fn push_ring_shape_matches_the_oracle_constants() {
        let config = PushRingConfig::ORACLE;
        assert_eq!(config.frame_slots(), 155_648);
        assert_eq!(config.sections, 4);
        assert_eq!(config.total_slots(), 622_592);
        assert_eq!(config.total_slots(), PUSH_RING_TOTAL_SLOTS);
        assert_eq!(config.sync_capacity(), 131_072);
        assert_eq!(
            config.frame_slots(),
            PUSH_RING_SYNC_SLOTS + PUSH_RING_WORKER_SLOTS
        );
        // A ring with no async partition gives the whole section to the sync path.
        let sync_only = PushRingConfig {
            worker_slots: 0,
            ..PushRingConfig::ORACLE
        };
        assert_eq!(sync_only.sync_capacity(), sync_only.frame_slots());
    }

    #[test]
    fn sampler_heap_hard_cap_is_2048() {
        assert!(validate_heap_slots(DescriptorHeapType::Sampler, 2_048).is_ok());
        let error = validate_heap_slots(DescriptorHeapType::Sampler, 4_096)
            .expect_err("4096 sampler descriptors made CreateDescriptorHeap fail");
        assert!(matches!(
            error,
            HeapError::SamplerHeapTooLarge {
                requested: 4_096,
                max: 2_048
            }
        ));
        let message = error.to_string();
        assert!(message.contains("4096"));
        assert!(message.contains("2048"));
        // `SlotAllocator::new` shares the cap, so no allocator can model an illegal heap.
        assert!(matches!(
            SlotAllocator::new(DescriptorHeapType::Sampler, 4_096),
            Err(HeapError::SamplerHeapTooLarge { .. })
        ));
    }

    #[test]
    fn heap_budget_rejects_zero_and_oversized_heaps() {
        let mut budget = HeapBudget::ORACLE;
        budget.sampler = 4_096;
        assert!(matches!(
            budget.validate(),
            Err(HeapError::SamplerHeapTooLarge { .. })
        ));
        budget = HeapBudget::ORACLE;
        budget.cbv_srv_uav = CBV_SRV_UAV_HEAP_TIER1_MAX + 1;
        assert!(matches!(
            budget.validate(),
            Err(HeapError::HeapTooLarge {
                kind: DescriptorHeapType::CbvSrvUav,
                ..
            })
        ));
        budget = HeapBudget::ORACLE;
        budget.per_context_rtv = 0;
        assert!(matches!(
            budget.validate(),
            Err(HeapError::ZeroHeapSlots {
                kind: DescriptorHeapType::Rtv
            })
        ));
        assert!(matches!(
            validate_heap_slots(DescriptorHeapType::Dsv, 0),
            Err(HeapError::ZeroHeapSlots {
                kind: DescriptorHeapType::Dsv
            })
        ));
    }

    #[test]
    fn heap_budget_has_no_global_frame_slot_heap() {
        // ERROR 538 fix: the only frame-view slots are per context. `FrameSlotSpace` sizes come from
        // the per-context budget fields; the legacy shared 256-slot heaps are not modelled at all.
        let budget = HeapBudget::ORACLE;
        assert_eq!(budget.per_context_rtv, PER_CONTEXT_RTV_SLOTS);
        assert_eq!(budget.per_context_dsv, PER_CONTEXT_DSV_SLOTS);
        // The legacy shared frame heap was 256 slots; the per-context one is 64x larger.
        const {
            assert!(
                PER_CONTEXT_RTV_SLOTS > 256,
                "the shared 256-slot heap is gone"
            )
        };
        let space = FrameSlotSpace::new();
        assert_eq!(space.rtv_capacity(), PER_CONTEXT_RTV_SLOTS);
        assert_eq!(space.dsv_capacity(), PER_CONTEXT_DSV_SLOTS);
        assert_eq!(space.rtv_used(), 0);
    }

    #[test]
    fn slot_allocator_bumps_then_reuses_freed_slots_lifo() {
        let mut allocator =
            SlotAllocator::new(DescriptorHeapType::CbvSrvUav, 4).expect("allocator");
        assert_eq!(allocator.allocate().expect("slot").index(), 0);
        assert_eq!(allocator.allocate().expect("slot").index(), 1);
        assert_eq!(allocator.allocate().expect("slot").index(), 2);
        assert_eq!(allocator.next(), 3);
        assert_eq!(allocator.live(), 3);
        allocator.release(HeapSlot::new(1)).expect("release");
        assert_eq!(allocator.free_count(), 1);
        assert_eq!(allocator.live(), 2);
        // LIFO: the freed slot comes back before the bump pointer advances.
        assert_eq!(allocator.allocate().expect("slot").index(), 1);
        assert_eq!(allocator.next(), 3);
        assert_eq!(allocator.live(), 3);
        assert_eq!(allocator.remaining(), 1);
    }

    #[test]
    fn slot_allocator_reports_exhaustion_with_the_oracle_numbers() {
        let mut allocator =
            SlotAllocator::new(DescriptorHeapType::CbvSrvUav, 2).expect("allocator");
        allocator.allocate().expect("slot 0");
        allocator.allocate().expect("slot 1");
        let error = allocator.allocate().expect_err("heap is full");
        assert!(matches!(
            error,
            HeapError::Exhausted {
                kind: DescriptorHeapType::CbvSrvUav,
                next: 2,
                free: 0,
                capacity: 2
            }
        ));
        assert_eq!(
            allocator.exhaustion_message(7, 1),
            "srv heap exhausted (next=2 free=0 pending=7 openLists=1)"
        );
        // The oracle's retry path: a released slot makes the next allocation succeed.
        allocator.release(HeapSlot::new(0)).expect("release");
        assert_eq!(allocator.allocate().expect("reused").index(), 0);
    }

    #[test]
    fn slot_allocator_rejects_double_release_and_unknown_slots() {
        let mut allocator = SlotAllocator::new(DescriptorHeapType::Sampler, 4).expect("allocator");
        let slot = allocator.allocate().expect("slot");
        allocator.release(slot).expect("first release");
        assert!(matches!(
            allocator.release(slot),
            Err(HeapError::DoubleRelease { slot: 0 })
        ));
        assert!(matches!(
            allocator.release(HeapSlot::new(3)),
            Err(HeapError::SlotOutOfRange { slot: 3, next: 1 })
        ));
    }

    #[test]
    fn frame_slot_space_resets_per_list_and_is_capped() {
        let mut space = FrameSlotSpace::with_capacities(2, 1).expect("space");
        assert_eq!(space.allocate_rtv().expect("rtv").index(), 0);
        assert_eq!(space.allocate_rtv().expect("rtv").index(), 1);
        assert!(matches!(
            space.allocate_rtv(),
            Err(HeapError::FrameViewExhausted {
                kind: DescriptorHeapType::Rtv,
                capacity: 2
            })
        ));
        assert_eq!(space.allocate_dsv().expect("dsv").index(), 0);
        assert!(matches!(
            space.allocate_dsv(),
            Err(HeapError::FrameViewExhausted { capacity: 1, .. })
        ));
        space.begin_list();
        assert_eq!(space.rtv_used(), 0);
        assert_eq!(space.dsv_used(), 0);
        assert_eq!(space.allocate_rtv().expect("rtv after reset").index(), 0);
    }

    #[test]
    fn push_user_visible_name_for_rtv_and_dsv_types() {
        assert_eq!(DescriptorHeapType::CbvSrvUav.legacy_name(), "srv");
        assert_eq!(DescriptorHeapType::Sampler.to_string(), "sampler");
        assert_eq!(DescriptorHeapType::Rtv.to_string(), "rtv");
        assert_eq!(DescriptorHeapType::Dsv.to_string(), "dsv");
        assert!(DescriptorHeapType::CbvSrvUav.can_be_shader_visible());
        assert!(!DescriptorHeapType::Rtv.can_be_shader_visible());
        assert!(!DescriptorHeapType::Dsv.can_be_shader_visible());
    }

    #[test]
    fn push_table_layout_places_the_null_tail_after_the_real_descriptors() {
        // 2 real SRVs, 1 reflected SRV, 1 real UAV, 2 reflected UAVs.
        let layout = PushTableLayout::new(2, 1, 1, 2).expect("layout");
        assert_eq!(layout.null_srv_start(), 2);
        assert_eq!(layout.uav_start(), 3);
        assert_eq!(layout.null_uav_start(), 4);
        assert_eq!(layout.total(), 6);
        assert_eq!(layout.null_tail_len(), 3);
        let writes = layout.writes();
        assert_eq!(writes.len() as u32, layout.total());
        assert_eq!(
            writes[0],
            PushWrite::Srv {
                index: 0,
                offset: 0
            }
        );
        assert_eq!(
            writes[1],
            PushWrite::Srv {
                index: 1,
                offset: 1
            }
        );
        assert_eq!(writes[2], PushWrite::NullSrv { offset: 2 });
        assert_eq!(
            writes[3],
            PushWrite::Uav {
                index: 0,
                offset: 3
            }
        );
        assert_eq!(writes[4], PushWrite::NullUav { offset: 4 });
        assert_eq!(writes[5], PushWrite::NullUav { offset: 5 });
        // The tail is the last `null_tail_len` writes, in lockstep with the appended ranges.
        assert_eq!(
            writes.iter().filter(|write| write.is_null()).count(),
            layout.null_tail_len() as usize
        );
        let offsets: Vec<u32> = writes.iter().map(|write| write.offset()).collect();
        assert_eq!(offsets, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn push_table_layout_counts_the_null_tail_in_the_reservation() {
        // ERROR 690: reserving only the real bindings leaves the reflected tail pointing at another
        // draw's descriptors. A ring sized for the real bindings must reject the layout.
        let ring_sized_for_bindings = PushRingConfig {
            sync_slots: 3,
            worker_slots: 0,
            sections: 2,
        };
        let layout = PushTableLayout::new(2, 1, 1, 2).expect("layout");
        assert_eq!(layout.total(), 6);
        let mut ring = PushRing::new(ring_sized_for_bindings).expect("ring");
        ring.begin_frame(0);
        let error = ring.reserve(&layout).expect_err("tail must not fit");
        assert!(matches!(
            error,
            HeapError::PushRingExhausted {
                next: 0,
                need: 6,
                capacity: 3,
                section: 0,
                fence: 0
            }
        ));
        assert!(error.to_string().contains("need=6"));
        // A layout without the tail does fit, which is exactly the bug this test documents.
        let without_tail = PushTableLayout::new(2, 1, 0, 0).expect("layout");
        assert_eq!(without_tail.total(), 3);
        assert!(ring.reserve(&without_tail).is_ok());
        assert_eq!(ring.slots_used(), 3);
    }

    #[test]
    fn push_table_ranges_and_fill_plan_stay_in_lockstep() {
        // ERROR 690 shape: 2 real SRVs + 1 reflected SV, 1 real UAV + 2 reflected UAVs. The root
        // signature ranges must cover the NULL tail, or the table tail points at another draw.
        let layout = PushTableLayout::new(2, 1, 1, 2).expect("layout");
        let srv = layout.srv_range().expect("srv range");
        let uav = layout.uav_range().expect("uav range");
        assert_eq!(srv.kind(), DescriptorKind::Srv);
        assert_eq!(srv.table_offset(), 0);
        assert_eq!(srv.count(), 3, "2 real SRVs + 1 reflected NULL SRV");
        assert_eq!(uav.table_offset(), layout.uav_start());
        assert_eq!(uav.table_offset(), 3);
        assert_eq!(uav.count(), 3, "1 real UAV + 2 reflected NULL UAVs");
        assert_eq!(uav.range().kind(), DescriptorKind::Uav);
        // The two ranges and the fill plan cover exactly the same slots.
        assert_eq!(srv.count() + uav.count(), layout.total());
        assert_eq!(layout.writes().len() as u32, srv.count() + uav.count());
        let range_slots: Vec<u32> = srv.table_range().chain(uav.range().table_range()).collect();
        let write_slots: Vec<u32> = layout.writes().iter().map(|write| write.offset()).collect();
        assert_eq!(range_slots, write_slots);
        // The last real UAV and the first NULL UAV are the slots the old bug clobbered.
        assert!(srv.contains(srv.slot(2).expect("slot")));
        assert!(!srv.contains(uav.slot(0).expect("slot")));

        // No SRV bindings at all: no range is declared (a zero-count range is illegal), but the NULL
        // UAV tail is still part of the UAV range and of the reservation.
        let uav_only = PushTableLayout::new(0, 1, 0, 1).expect("layout");
        assert!(uav_only.srv_range().is_none());
        let range = uav_only.uav_range().expect("uav range");
        assert_eq!(range.table_offset(), 0);
        assert_eq!(range.count(), 2);
        assert_eq!(range.count(), uav_only.total());
        let empty = PushTableLayout::new(0, 0, 0, 0).expect("layout");
        assert!(empty.srv_range().is_none());
        assert!(empty.uav_range().is_none());
    }

    #[test]
    fn push_ring_sections_rotate_on_the_fence_value() {
        let mut ring = PushRing::oracle();
        let layout = PushTableLayout::new(1, 1, 0, 0).expect("layout");
        for (fence, expected_section) in [(0u64, 0u32), (1, 1), (2, 2), (3, 3), (4, 0), (7, 3)] {
            ring.begin_frame(fence);
            assert_eq!(ring.section(), expected_section);
            assert_eq!(
                ring.section_base(),
                expected_section * PUSH_RING_FRAME_SLOTS
            );
            assert_eq!(ring.slots_used(), 0);
            let allocation = ring.reserve(&layout).expect("reserve");
            assert_eq!(allocation.section, expected_section);
            assert_eq!(
                allocation.first_slot(),
                expected_section * PUSH_RING_FRAME_SLOTS
            );
            assert_eq!(
                allocation.slot(0),
                Some(expected_section * PUSH_RING_FRAME_SLOTS)
            );
            assert_eq!(
                allocation.slot(1),
                Some(expected_section * PUSH_RING_FRAME_SLOTS + 1)
            );
            assert_eq!(allocation.slot(2), None);
            assert_eq!(ring.slots_used(), 2);
            assert_eq!(ring.slots_remaining(), PUSH_RING_SYNC_SLOTS - 2);
        }
    }

    #[test]
    fn push_ring_rejects_a_reservation_that_would_cross_its_section() {
        let mut ring = PushRing::new(PushRingConfig {
            sync_slots: 4,
            worker_slots: 0,
            sections: 2,
        })
        .expect("ring");
        ring.begin_frame(1);
        let two = PushTableLayout::new(2, 0, 0, 0).expect("layout");
        let three = PushTableLayout::new(3, 0, 0, 0).expect("layout");
        ring.reserve(&two).expect("first reservation");
        let error = ring.reserve(&three).expect_err("section is nearly full");
        assert!(matches!(
            error,
            HeapError::PushRingExhausted {
                next: 2,
                need: 3,
                capacity: 4,
                section: 1,
                fence: 1
            }
        ));
        // The failed reservation did not consume slots.
        assert_eq!(ring.slots_used(), 2);
        // A zero-size layout succeeds (the oracle's early return) and consumes nothing.
        let empty = PushTableLayout::new(0, 0, 0, 0).expect("layout");
        let allocation = ring.reserve(&empty).expect("empty reservation");
        assert_eq!(allocation.total, 0);
        assert_eq!(ring.slots_used(), 2);
    }

    #[test]
    fn push_table_layout_rejects_offset_overflow() {
        assert!(matches!(
            PushTableLayout::new(u32::MAX, 1, 0, 0),
            Err(HeapError::LayoutOverflow { .. })
        ));
        assert!(matches!(
            PushTableLayout::new(0, u32::MAX, 1, 0),
            Err(HeapError::LayoutOverflow { .. })
        ));
        let empty = PushTableLayout::new(0, 0, 0, 0).expect("layout");
        assert!(empty.is_empty());
        assert_eq!(empty.total(), 0);
        assert!(empty.writes().is_empty());
    }

    #[test]
    fn push_ring_config_and_reservations_cannot_overflow_the_slot_space() {
        // A ring whose sections do not fit u32 absolute slots is rejected instead of wrapping the
        // section base onto an in-flight section.
        let gigantic = PushRingConfig {
            sync_slots: u32::MAX,
            worker_slots: 0,
            sections: 2,
        };
        assert!(matches!(
            gigantic.validate(),
            Err(HeapError::PushRingTooLarge { max: u32::MAX, .. })
        ));
        assert!(matches!(
            PushRing::new(gigantic),
            Err(HeapError::PushRingTooLarge { .. })
        ));
        // A crafted layout whose total does not fit the section is an error, not a debug panic.
        let mut ring = PushRing::new(PushRingConfig {
            sync_slots: 8,
            worker_slots: 0,
            sections: 2,
        })
        .expect("ring");
        let huge = PushTableLayout::new(u32::MAX - 1, 0, 0, 0).expect("layout");
        assert_eq!(huge.total(), u32::MAX - 1);
        assert!(matches!(
            ring.reserve(&huge),
            Err(HeapError::PushRingExhausted { need, capacity: 8, .. }) if need == u32::MAX - 1
        ));
        assert_eq!(ring.slots_used(), 0);
    }
}
