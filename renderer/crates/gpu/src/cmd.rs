//! D3D12 command recording: the 3-slot ring, fence tickets, the deferred-delete machine,
//! state-tracked copies/clears and render passes (W2 units C5/C6).
//!
//! The frozen oracle is `native/src/dx12_device.cpp`: `createCommandEncoder` 2530,
//! `beginCommandList(WithWait)` 2592-2703, `endCommandList` 2705-2764, `submitCommandList`
//! 2766-2834, `waitForFenceValue` 2836-2854, the copy paths 3013-3587 and the render pass
//! 3589-3754; the draw-state half it records for C9 is `setPipeline` 5157, `pushDescriptors`
//! 5250-5558 and `rebindOwnDrawState` 5145. The pipeline objects themselves are
//! [`crate::pipeline`]; this module is the only place that calls the command list.
//!
//! # Ownership
//!
//! [`CommandContext`] owns
//!
//! * a [`CommandRing`] of three `(allocator, list)` slots (the oracle's `allocators[3]` /
//!   `commandLists[3]`, P55), each with the queue-fence value of its last submission,
//! * one [`ResourceStateTracker`] and the `ResourceId -> ID3D12Resource` table the end-of-list
//!   `COMMON` restore needs,
//! * one [`FrameViewAllocator`] (the per-context RTV/DSV heaps, ERROR 538),
//! * one lazily created [`DrawHeap`] descriptor ring and the draw-state cache,
//! * one [`CopyScratch`] bump allocator (the S5 packed-copy staging blocks),
//! * one [`RetireQueue`] for the objects *it* creates (the staging blocks).
//!
//! It does **not** own the device or the queue fence: the fence is the device's queue fence and
//! is only cloned as a raw `ID3D12Fence` so `flush_deletes` can read `GetCompletedValue`
//! without a device borrow (the deferred-delete machine must be runnable from the render
//! thread after present, like `flushPendingDeletes` at `dx12_device.cpp:7252`).
//!
//! # The ring contract
//!
//! `begin` picks slot `submits % 3`, waits that slot's own last-submitted fence value, then
//! resets the allocator and list. Frame *N* therefore reuses frame *N-3*'s slot, and the
//! submit that references it has completed — the oracle's P55 fix, which raised the renderer
//! from "GPU 33 % / CPU 29 % busy at 680 FPS" to concurrent recording. One list is open at a
//! time per context; `begin` is idempotent and `end` is idempotent.
//!
//! # The deferred-delete contract (`#921`, `flushPendingDeletes`)
//!
//! [`RetireQueue::retire`] records the fence value the object must outlive:
//!
//! * a context list is open (process-wide count, [`CommandSync`]) → the sentinel
//!   [`FENCE_BLOCKED_BY_OPEN_LIST`], because an unsubmitted list may reference the object and
//!   its submission fence is unknown;
//! * otherwise the current queue-fence value + 1, which covers the submit racing this call.
//!
//! [`RetireQueue::flush`] back-fills the sentinel **only when the open-list count is 0** and
//! then frees entries with `required_fence <= completed`. Nothing is released while a list or
//! the GPU may still reference it. Deletes are *not* run inside `end`/`submit`: the caller
//! runs [`CommandContext::flush_deletes`] after present (the oracle's post-present point),
//! and [`CommandContext::destroy`] drains on teardown.
//!
//! # Copies
//!
//! Both texture copy directions go through [`crate::footprint`]'s plans, so the
//! `D3D12_PLACED_SUBRESOURCE_FOOTPRINT` rules cannot be bypassed: `RowPitch % 256 == 0`,
//! `Offset % 512 == 0`, BC rows are block rows. A compact source is repacked on the CPU into
//! one of the context's 512-aligned staging blocks and copied with **one** legal
//! `CopyTextureRegion` (the S5 fix); the staging block is retired with the list.
//! `copy_texture_to_buffer` still has the oracle's spec-invalid compact per-row readback path
//! (documented residual: it needs a padded readback allocation on the Java side).

#![allow(unsafe_code)] // D3D12 command-list/descriptor calls; every block has a `SAFETY:` note.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use thiserror::Error;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, PCWSTR};

use redstone_diag::{Level, counter, diag, evidence};

use crate::contracts::{
    AttachmentSize, BufferDescription, ContractError, PassViewport, ScissorRect, StrideBytes,
};
use crate::descriptor::{DescriptorError, DescriptorWriter, FrameViewAllocator};
use crate::device::Device;
use crate::error::GpuError;
use crate::fence::FenceValues;
use crate::footprint::{
    BufferToTextureRequest, DxgiFormat, FootprintError, ReadbackPlan, TextureToBufferRequest,
    UploadPlan,
};
use crate::heap::{FENCE_BLOCKED_BY_OPEN_LIST, HeapError, HeapSlot, PushTableLayout};
use crate::pipeline::{
    BindingClass, ComputePipeline, DrawBinding, DrawHeap, GraphicsPipeline, PipelineError,
    PrimitiveTopology,
};
use crate::resource::{
    Barrier, BarrierKind, Buffer, BufferUsage, ClearHint, GpuFormat, HeapKind, MapAccess,
    ResourceError, ResourceId, ResourceShape, ResourceState, ResourceStateTracker, ResourceUse,
    SrvViewDescription, Texture, TextureDescription, TextureUsage, TransitionError,
    TransitionOutcome, TransitionRequest, UavViewDescription,
};

/// Depth of the command ring: three frames in flight (`RING_SLOTS`).
pub const RING_SLOTS: usize = 3;

/// Entries in the per-context direct-mapped transition cache. Eight covers the handful of
/// uniform buffers and textures a draw's binding table touches.
const STATE_CACHE_SLOTS: usize = 8;

/// Bounded wait for a per-slot fence before `Reset` (oracle: 5 s).
///
/// A GPU stuck for longer is a hang; waiting forever would freeze the client with no evidence.
pub const COMMAND_WAIT_TIMEOUT: Duration = Duration::from_millis(5_000);

/// Size of one packed-copy staging block (oracle `kPackedCopyScratchBlock`, 1 MiB).
///
/// Requests larger than this get a dedicated block so one huge upload cannot fragment the ring.
pub const COPY_SCRATCH_BLOCK_BYTES: u64 = 1 << 20;

/// Alignment of a packed-copy staging offset (`D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`).
pub const COPY_SCRATCH_ALIGNMENT: u64 = 512;

/// Submit diagnostic interval in fence values (oracle logs every 30).
pub const SUBMIT_LOG_INTERVAL: u64 = 30;

/// A rejected command recording/submission.
#[derive(Debug, Error)]
pub enum CommandError {
    /// The operation needs an open command list.
    #[error("{op}: no open command list")]
    NoOpenList {
        /// Call site.
        op: &'static str,
    },

    /// The operation needs an open render pass.
    #[error("{op}: no open render pass")]
    NoRenderPass {
        /// Call site.
        op: &'static str,
    },

    /// A render pass is already open, or an attachment was bound with no pass.
    #[error("render pass state: {op}")]
    RenderPassState {
        /// Call site and what was wrong.
        op: &'static str,
    },

    /// The render pass has no attachment at all.
    #[error("begin_render_pass: at least one colour or depth attachment is required")]
    EmptyRenderPass,

    /// A colour texture does not carry `RENDER_ATTACHMENT`.
    #[error("texture format ordinal {ordinal} is not a render target (missing RENDER_ATTACHMENT)")]
    NotRenderAttachment {
        /// `GpuFormat` ordinal.
        ordinal: u32,
    },

    /// A depth attachment is not a depth texture.
    #[error("texture format ordinal {ordinal} has no depth aspect")]
    NotDepthTexture {
        /// `GpuFormat` ordinal.
        ordinal: u32,
    },

    /// A `ClearHint` of the wrong kind was passed to a clear.
    #[error("{op}: clear hint kind does not match the attachment")]
    WrongClearKind {
        /// Call site.
        op: &'static str,
    },

    /// An optimized-clear helper was used on a texture that carries no matching hint.
    #[error("{op}: the texture has no colour optimized clear value")]
    MissingClearHint {
        /// Call site.
        op: &'static str,
    },

    /// The debug layer reported corruption, errors or warnings while the probe recorded.
    #[error(
        "validation session is dirty: corruption={corruption} error={error} warning={warning} \
         distinct message(s) ({detail})"
    )]
    ValidationDirty {
        /// Distinct corruption-severity messages.
        corruption: u32,
        /// Distinct error-severity messages.
        error: u32,
        /// Distinct warning-severity messages.
        warning: u32,
        /// First few offending messages, `SEVERITY#id text` separated by ` | `.
        detail: String,
    },

    /// The debug layer is on but its validation sink could not be observed, so the probe cannot
    /// assert a clean session and refuses to claim one.
    #[error("validation sink not observable: {detail}")]
    ValidationUnobservable {
        /// What was missing (sink file, session line, …).
        detail: String,
    },

    /// A byte range does not fit the resource.
    #[error("{op}: range [{start}, {end}) is outside the {size}-byte resource")]
    RangeOutOfBounds {
        /// Call site.
        op: &'static str,
        /// First byte.
        start: u64,
        /// One past the last byte.
        end: u64,
        /// Resource size in bytes.
        size: u64,
    },

    /// A copy size was zero.
    #[error("{op}: copy size must be non-zero")]
    ZeroCopy {
        /// Call site.
        op: &'static str,
    },

    /// D3D12 requires 4-byte aligned buffer copy offsets and sizes.
    #[error("{op}: {field}={value} is not {alignment}-byte aligned")]
    UnalignedCopy {
        /// Call site.
        op: &'static str,
        /// Which argument.
        field: &'static str,
        /// Offending value.
        value: u64,
        /// Required alignment.
        alignment: u64,
    },

    /// D3D12 requires the `ExecuteIndirect` argument/count offset to be 4-byte aligned.
    #[error("{op}: {field}={value} is not {alignment}-byte aligned")]
    UnalignedIndirect {
        /// Call site.
        op: &'static str,
        /// Which argument (`offset` or `countOffset`).
        field: &'static str,
        /// Offending value.
        value: u64,
        /// Required alignment.
        alignment: u64,
    },

    /// A texture region lies outside the mip.
    #[error("{op}: region {x},{y} {width}x{height} is outside the {mip_width}x{mip_height} mip")]
    RegionOutOfBounds {
        /// Call site.
        op: &'static str,
        /// Region origin x.
        x: u32,
        /// Region origin y.
        y: u32,
        /// Region width.
        width: u32,
        /// Region height.
        height: u32,
        /// Mip width in texels.
        mip_width: u32,
        /// Mip height in texels.
        mip_height: u32,
    },

    /// Two textures of different formats cannot be copied.
    #[error("{op}: source format ordinal {src} differs from destination ordinal {dst}")]
    FormatMismatch {
        /// Call site.
        op: &'static str,
        /// Source ordinal.
        src: u32,
        /// Destination ordinal.
        dst: u32,
    },

    /// The committed resource description carries more mip levels or layers than requested.
    #[error("{op}: subresource mip={mip} layer={layer} is outside mips={mips} layers={layers}")]
    SubresourceOutOfBounds {
        /// Call site.
        op: &'static str,
        /// Mip index.
        mip: u32,
        /// Array layer / volume slice.
        layer: u32,
        /// Mip levels.
        mips: u32,
        /// Array layers or volume depth.
        layers: u32,
    },

    /// A draw needs a pipeline before descriptors/vertex buffers can be interpreted.
    #[error("{op}: no graphics pipeline is bound")]
    NoPipeline {
        /// Call site.
        op: &'static str,
    },

    /// The draw binding list does not match the pipeline's captured binding table.
    #[error("{op}: {bindings} binding(s) supplied, the pipeline's CreateInfo declares {declared}")]
    BindingCountMismatch {
        /// Call site.
        op: &'static str,
        /// Supplied bindings.
        bindings: usize,
        /// Declared bindings.
        declared: usize,
    },

    /// The draw binding at `index` fills a different descriptor class than the pipeline declares.
    #[error("{op}: binding #{index} is a {actual}, the pipeline declares a {expected}")]
    BindingClassMismatch {
        /// Call site.
        op: &'static str,
        /// Binding index.
        index: usize,
        /// Expected class.
        expected: &'static str,
        /// Supplied class.
        actual: &'static str,
    },

    /// A dispatch's constant block is larger than the pipeline declared.
    #[error("{op}: {count} constant DWORD(s) supplied, the pipeline declares {declared}")]
    TooManyConstants {
        /// Call site.
        op: &'static str,
        /// Supplied DWORDs.
        count: u32,
        /// Declared DWORDs.
        declared: u32,
    },

    /// A compute binding is empty or out of range.
    #[error("{op}: {kind} binding #{index} is invalid ({reason})")]
    InvalidBinding {
        /// Call site.
        op: &'static str,
        /// `SRV` or `UAV`.
        kind: &'static str,
        /// Binding index.
        index: usize,
        /// Why it was rejected.
        reason: &'static str,
    },

    /// A vertex buffer offset is outside the buffer.
    #[error("set_vertex_buffer: offset {offset} is outside the {size}-byte buffer")]
    VertexOffsetOutOfBounds {
        /// Byte offset.
        offset: u64,
        /// Buffer size.
        size: u64,
    },

    /// A vertex buffer offset is outside the buffer.
    #[error("set_vertex_buffer: input slot {slot} is outside 0..{max}")]
    VertexSlotOutOfRange {
        /// Slot index.
        slot: u32,
        /// Maximum.
        max: u32,
    },

    /// A binding of size > 4 GiB cannot be expressed in a D3D12 view.
    #[error("{op}: {bytes}-byte view exceeds the D3D12 u32 view limit")]
    ViewTooLarge {
        /// Call site.
        op: &'static str,
        /// Byte count.
        bytes: u64,
    },

    /// The rasteriser region cannot be expressed as a `RECT`.
    #[error("{op}: scissor {x},{y} {width}x{height} exceeds the D3D12 RECT range")]
    ScissorTooLarge {
        /// Call site.
        op: &'static str,
        /// Left edge.
        x: u32,
        /// Top edge.
        y: u32,
        /// Width.
        width: u32,
        /// Height.
        height: u32,
    },

    /// A pipeline/descriptor-layer failure.
    #[error(transparent)]
    Pipeline(#[from] PipelineError),

    /// A D3D12 call failed.
    #[error(transparent)]
    Gpu(#[from] GpuError),

    /// A contract type rejected a value.
    #[error(transparent)]
    Contract(#[from] ContractError),

    /// The resource layer rejected a transition or a map.
    #[error(transparent)]
    Resource(#[from] ResourceError),

    /// The state tracker rejected a transition (illegal use for the resource shape).
    #[error(transparent)]
    Transition(#[from] TransitionError),

    /// The copy-footprint planner rejected a request.
    #[error(transparent)]
    Footprint(#[from] FootprintError),

    /// The descriptor/heap layer rejected a slot or a write.
    #[error(transparent)]
    Heap(#[from] HeapError),

    /// The descriptor layer rejected a view write.
    #[error(transparent)]
    Descriptor(#[from] DescriptorError),
}

impl CommandError {
    /// Whether the underlying failure is a removed/hung/reset device.
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::Gpu(error) => error.is_device_lost(),
            Self::Pipeline(error) => error.is_device_lost(),
            Self::Resource(error) => error.is_device_lost(),
            Self::Descriptor(error) => error.is_device_lost(),
            Self::Heap(error) => error.is_device_lost(),
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Process-wide command state
// ---------------------------------------------------------------------------

/// The process-wide open-list count and highest submitted queue-fence value.
///
/// These two numbers are the whole input of the deferred-delete machine
/// (`gOpenListCount` + `gCtx.queueFenceValue`, `dx12_device.cpp:867-953`, `:1940-1942`) and
/// they are process-wide in the oracle because *any* open list may reference *any* resource.
/// Every [`CommandContext`] holds a clone of the same [`CommandSync`]; W6's render thread will
/// rely on the shared counter exactly like the oracle's three flush call sites did.
#[derive(Debug, Clone)]
pub struct CommandSync {
    inner: Arc<Mutex<SyncState>>,
}

#[derive(Debug, Default)]
struct SyncState {
    open_lists: u32,
    queue_fence_value: u64,
    /// The device queue fence's own counter, attached by [`CommandContext::new`].
    ///
    /// [`Self::queue_fence_value`] is the local counter the context group has observed. A
    /// submission from a context with a *different* [`CommandSync`] (the DXR smoke probe, the
    /// W4 pass helpers, a Java helper encoder) advances the device fence without touching this
    /// group, so the local value alone is not the process-wide value the oracle's
    /// `gCtx.queueFenceValue` was. Mirroring the attached counter makes the JNI
    /// `dx12GetFenceValue` + 1 token describe *this* submission instead of an already-completed
    /// one (the intermittent `buffer copy readback mismatch at 1`).
    device_counter: Option<Arc<FenceValues>>,
}

impl CommandSync {
    /// A fresh sync group (no open list, local queue fence at 0).
    ///
    /// [`CommandContext::new`] attaches the device fence's counter to the sync it receives, after
    /// which [`Self::queue_fence_value`] also covers submissions made by contexts with a
    /// different sync. A bare `CommandSync::new()` with no context (CPU-only tests) keeps the
    /// local-counter behaviour.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(SyncState::default())),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SyncState> {
        // A poisoned lock only means a previous holder panicked while mutating two integers;
        // recovering keeps the teardown path from panicking a second time.
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Number of open command lists across every context.
    pub fn open_lists(&self) -> u32 {
        self.lock().open_lists
    }

    /// The highest queue-fence value handed out so far.
    ///
    /// When a device counter is attached this is the maximum of the values this sync group has
    /// recorded and the device fence's latest handed-out value, i.e. the same process-wide number
    /// the frozen oracle's `gCtx.queueFenceValue` exposed. Before attachment (a bare
    /// `CommandSync::new()` in a CPU-only test) it is just the local counter.
    pub fn queue_fence_value(&self) -> u64 {
        let state = self.lock();
        match &state.device_counter {
            Some(counter) => state.queue_fence_value.max(counter.current()),
            None => state.queue_fence_value,
        }
    }

    /// Mirror `counter` (the device queue fence's authoritative value source).
    ///
    /// Called by [`CommandContext::new`]; attaching the same counter twice is a no-op. A second,
    /// different counter is ignored (one process owns one device queue). Only the *fence value*
    /// is shared: the open-list count stays per sync group, because it only needs to cover the
    /// lists this group retires against.
    pub fn attach_device_counter(&self, counter: Arc<FenceValues>) {
        let mut state = self.lock();
        if state.device_counter.is_none() {
            state.device_counter = Some(counter);
        }
    }

    /// Record a completed `Signal` value; the counter never moves backwards.
    pub fn update_queue_fence(&self, value: u64) -> u64 {
        let mut state = self.lock();
        state.queue_fence_value = state.queue_fence_value.max(value);
        state.queue_fence_value
    }

    /// Register a list begin; returns the new open-list count.
    pub fn begin_list(&self) -> u32 {
        let mut state = self.lock();
        state.open_lists = state.open_lists.saturating_add(1);
        state.open_lists
    }

    /// Register a list end; returns the new open-list count.
    pub fn end_list(&self) -> u32 {
        let mut state = self.lock();
        state.open_lists = state.open_lists.saturating_sub(1);
        state.open_lists
    }

    /// The fence value a resource destroyed *now* must outlive ([`retire_required_fence`]).
    ///
    /// [`retire_required_fence`]: crate::resource::retire_required_fence
    pub fn required_fence(&self) -> u64 {
        let state = self.lock();
        crate::resource::retire_required_fence(state.open_lists, state.queue_fence_value)
    }
}

impl Default for CommandSync {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Deferred deletes
// ---------------------------------------------------------------------------

/// Counters for a [`RetireQueue`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetireStats {
    /// Objects handed to [`RetireQueue::retire`].
    pub retired: u64,
    /// Entries recorded with the open-list sentinel.
    pub blocked: u64,
    /// Sentinel entries back-filled to a real fence value.
    pub resolved_blocked: u64,
    /// Objects actually released.
    pub released: u64,
}

/// One deferred object and the queue-fence value it must outlive.
#[derive(Debug)]
struct RetireEntry<T> {
    object: T,
    required_fence: u64,
}

/// The deferred-delete machine (`flushPendingDeletes`, `dx12_device.cpp:867-953`).
///
/// The queue is generic over the retired value so W2's surface layer and W3's passes can each
/// own one; the *open-list count and queue fence are shared* through [`CommandSync`], which is
/// what makes the sentinel back-fill correct across contexts.
///
/// Invariants (each one is a test):
///
/// * nothing is released while `sync.open_lists() > 0` and the entry still carries the
///   sentinel: the unknown submission fence may be arbitrarily far in the future;
/// * a sentinel entry is back-filled at most once, and only when the count is 0;
/// * an entry is released only when `required_fence <= completed`.
#[derive(Debug)]
pub struct RetireQueue<T> {
    entries: Vec<RetireEntry<T>>,
    stats: RetireStats,
}

impl<T> Default for RetireQueue<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            stats: RetireStats::default(),
        }
    }
}

impl<T> RetireQueue<T> {
    /// An empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of queued objects.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of entries still carrying the open-list sentinel.
    pub fn blocked_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.required_fence == FENCE_BLOCKED_BY_OPEN_LIST)
            .count()
    }

    /// The required fence value of every entry, in queue order (tests and evidence).
    pub fn required_fences(&self) -> Vec<u64> {
        self.entries
            .iter()
            .map(|entry| entry.required_fence)
            .collect()
    }

    /// Counters.
    pub const fn stats(&self) -> RetireStats {
        self.stats
    }

    /// Queue `object`, returning the fence value it must outlive.
    ///
    /// With any open list this is the [`FENCE_BLOCKED_BY_OPEN_LIST`] sentinel; with none it is
    /// the current queue-fence value + 1 (the oracle's `queueFenceValue + 1`, which covers the
    /// submit racing this call).
    pub fn retire(&mut self, object: T, sync: &CommandSync) -> u64 {
        let required_fence = sync.required_fence();
        if required_fence == FENCE_BLOCKED_BY_OPEN_LIST {
            self.stats.blocked += 1;
        }
        self.stats.retired += 1;
        self.entries.push(RetireEntry {
            object,
            required_fence,
        });
        required_fence
    }

    /// Release every entry that the GPU is provably done with.
    ///
    /// The sentinel is back-filled to `sync.queue_fence_value()` only when no list is open
    /// (the oracle's `canResolveBlocked`, 893-908): with all lists submitted, every fence value
    /// those lists can ever have is `<= queue_fence_value`.
    pub fn flush(&mut self, completed: u64, sync: &CommandSync) -> Vec<T> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        let backfill = if sync.open_lists() == 0 {
            Some(sync.queue_fence_value())
        } else {
            None
        };
        let mut released = Vec::new();
        let mut keep = Vec::with_capacity(self.entries.len());
        for mut entry in std::mem::take(&mut self.entries) {
            if entry.required_fence == FENCE_BLOCKED_BY_OPEN_LIST {
                match backfill {
                    Some(value) => {
                        entry.required_fence = value;
                        self.stats.resolved_blocked += 1;
                    }
                    None => {
                        keep.push(entry);
                        continue;
                    }
                }
            }
            if entry.required_fence <= completed {
                self.stats.released += 1;
                released.push(entry.object);
            } else {
                keep.push(entry);
            }
        }
        self.entries = keep;
        released
    }

    /// Release everything unconditionally (teardown; the caller guarantees the GPU is idle).
    pub fn drain_all(&mut self) -> Vec<T> {
        let drained = std::mem::take(&mut self.entries);
        self.stats.released += drained.len() as u64;
        drained.into_iter().map(|entry| entry.object).collect()
    }
}

/// A resource a [`CommandContext`] created and must release through its retire queue.
#[derive(Debug)]
pub enum Retired {
    /// A committed texture.
    Texture(Texture),
    /// A committed buffer (the packed-copy staging blocks).
    Buffer(Buffer),
}

// ---------------------------------------------------------------------------
// Fence tickets
// ---------------------------------------------------------------------------

/// The queue-fence value a submission was signalled with (the oracle's `fence token`).
///
/// `FenceTicket`s are monotonic and never reused; [`CommandContext::wait_for_fence`] waits for
/// one, and the surface layer records it per back buffer (`surfaceFences`, 2813-2824).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FenceTicket {
    value: u64,
}

impl FenceTicket {
    /// A ticket for `value`.
    pub const fn new(value: u64) -> Self {
        Self { value }
    }

    /// The value a wait must target.
    pub const fn value(self) -> u64 {
        self.value
    }

    /// Whether `completed` has reached this ticket.
    pub fn is_complete(self, completed: u64) -> bool {
        crate::fence::reached(completed, self.value)
    }
}

impl fmt::Display for FenceTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "fence#{}", self.value)
    }
}

// ---------------------------------------------------------------------------
// Ring
// ---------------------------------------------------------------------------

/// One `(allocator, list)` slot of the command ring.
#[derive(Debug)]
struct RingSlot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// Queue-fence value of this slot's last submission (`slotFence[3]`).
    last_fence: u64,
}

/// The three-slot command ring (`allocators[3]` + `commandLists[3]`, P55).
#[derive(Debug)]
struct CommandRing {
    slots: Vec<RingSlot>,
    current: usize,
}

impl CommandRing {
    fn create(device: &Device) -> Result<Self, CommandError> {
        let mut slots = Vec::with_capacity(RING_SLOTS);
        for index in 0..RING_SLOTS {
            // SAFETY: the device is live; both out parameters are owned COM interfaces.
            let allocator: ID3D12CommandAllocator = unsafe {
                device
                    .raw_device()
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            }
            .map_err(|error| {
                CommandError::Gpu(GpuError::hresult("CreateCommandAllocator", &error))
            })?;
            // SAFETY: `allocator` outlives the call (it is moved into the slot below) and there
            // is no initial PSO.
            let list: ID3D12GraphicsCommandList = unsafe {
                device.raw_device().CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
            }
            .map_err(|error| CommandError::Gpu(GpuError::hresult("CreateCommandList", &error)))?;
            // `CreateCommandList` returns an open list; close it so only `begin` transitions it.
            // SAFETY: the list is live and a freshly created list is in the recording state.
            unsafe { list.Close() }
                .map_err(|error| CommandError::Gpu(GpuError::hresult("Close", &error)))?;
            set_command_object_name(&list, &format!("dx12-cmdlist ring={index}"));
            slots.push(RingSlot {
                allocator,
                list,
                last_fence: 0,
            });
        }
        counter!("gpu.cmd.ring.created").inc();
        Ok(Self { slots, current: 0 })
    }

    fn slot(&self) -> &RingSlot {
        &self.slots[self.current]
    }

    fn slot_mut(&mut self) -> &mut RingSlot {
        &mut self.slots[self.current]
    }

    fn list(&self) -> &ID3D12GraphicsCommandList {
        &self.slots[self.current].list
    }
}

/// Which ring slot a context uses for its `submits`-th list (`fenceValue % 3`, 2603).
pub const fn ring_slot(submits: u64) -> usize {
    (submits % RING_SLOTS as u64) as usize
}

/// The D3D12 subresource index of `(mip, layer)` in a texture of `mip_levels` mips.
///
/// 2D array textures flatten `mip + layer * mip_levels`; a 3D volume has no array dimension,
/// so the slice index travels as the copy's `z` argument instead (`copyBufferToTexture`,
/// 3420-3427).
pub const fn subresource_index(mip: u32, layer: u32, mip_levels: u32) -> u32 {
    mip + layer * mip_levels
}

// ---------------------------------------------------------------------------
// Packed-copy staging
// ---------------------------------------------------------------------------

/// The per-list packed-copy staging blocks (S5).
///
/// A compact source row layout is not a legal `D3D12_PLACED_SUBRESOURCE_FOOTPRINT`, so the
/// rows are repacked on the CPU into one of these blocks and copied with one legal
/// `CopyTextureRegion`. Blocks are 512-aligned bump-allocated, are owned by the list that
/// created them, and are retired through the context's [`RetireQueue`] at `end`
/// (`reservePackedCopyScratch` / `releasePackedCopyScratch`, 2280-2347).
#[derive(Debug, Default)]
struct CopyScratch {
    blocks: Vec<Buffer>,
    current: Option<usize>,
    used: u64,
}

impl CopyScratch {
    /// Start a new list: keep the existing blocks (they are still referenced by the list being
    /// recorded) but restart the bump pointer; `end` retires them all.
    fn begin_list(&mut self) {
        self.current = None;
        self.used = 0;
    }

    /// Append a block of `bytes` (already aligned) and return its index.
    fn push_block(&mut self, device: &Device, bytes: u64) -> Result<usize, CommandError> {
        let usage = BufferUsage::UPLOAD;
        let description = BufferDescription::for_buffer(1, bytes)?;
        let block = Buffer::create(device, usage, description)?;
        self.blocks.push(block);
        counter!("gpu.cmd.copy_scratch.block").inc();
        Ok(self.blocks.len() - 1)
    }

    /// Reserve `bytes` and return `(block index, 512-aligned offset)`.
    fn reserve(&mut self, device: &Device, bytes: u64) -> Result<(usize, u64), CommandError> {
        if bytes == 0 {
            return Err(CommandError::ZeroCopy {
                op: "copyBufferToTexture staging",
            });
        }
        let aligned = align_up(bytes, COPY_SCRATCH_ALIGNMENT);
        // A request larger than a block gets its own block and does not disturb the bump
        // pointer of the current one (oracle 2312-2321).
        if bytes > COPY_SCRATCH_BLOCK_BYTES {
            let index = self.push_block(device, aligned)?;
            return Ok((index, 0));
        }
        let index = match self.current {
            Some(index) => index,
            None => {
                let index = self.push_block(device, COPY_SCRATCH_BLOCK_BYTES)?;
                self.current = Some(index);
                self.used = 0;
                index
            }
        };
        let offset = align_up(self.used, COPY_SCRATCH_ALIGNMENT);
        if offset + aligned > self.blocks[index].size() {
            // The request fits one block but not the rest of this one: start a fresh block.
            let index = self.push_block(device, COPY_SCRATCH_BLOCK_BYTES)?;
            self.current = Some(index);
            self.used = aligned;
            return Ok((index, 0));
        }
        self.used = offset + aligned;
        Ok((index, offset))
    }

    /// Hand every block over for deferred release.
    fn take_blocks(&mut self) -> Vec<Buffer> {
        self.current = None;
        self.used = 0;
        std::mem::take(&mut self.blocks)
    }

    fn block(&mut self, index: usize) -> &mut Buffer {
        &mut self.blocks[index]
    }

    fn block_ref(&self, index: usize) -> &Buffer {
        &self.blocks[index]
    }
}

/// Round `value` up to `alignment` (a power of two).
const fn align_up(value: u64, alignment: u64) -> u64 {
    (value + alignment - 1) & !(alignment - 1)
}

// ---------------------------------------------------------------------------
// Barrier encoding
// ---------------------------------------------------------------------------

/// One `D3D12_RESOURCE_BARRIER` that owns the COM reference it holds for the call.
///
/// `D3D12_RESOURCE_TRANSITION_BARRIER::pResource` is `ManuallyDrop<Option<ID3D12Resource>>` in
/// the `windows` bindings: the struct holds a raw pointer and never releases it. Cloning the
/// interface would take one `AddRef` per barrier and leak it, so [`OwnedBarrier`] recovers and
/// drops exactly that reference when it goes out of scope after the command-list call.
struct OwnedBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl OwnedBarrier {
    fn transition(
        resource: &ID3D12Resource,
        before: ResourceState,
        after: ResourceState,
        subresource: u32,
    ) -> Self {
        let transition = D3D12_RESOURCE_TRANSITION_BARRIER {
            pResource: ManuallyDrop::new(Some(resource.clone())),
            Subresource: subresource,
            StateBefore: before.d3d12(),
            StateAfter: after.d3d12(),
        };
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(transition),
                },
            },
        }
    }

    fn uav(resource: &ID3D12Resource) -> Self {
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: ManuallyDrop::new(Some(resource.clone())),
                    }),
                },
            },
        }
    }

    fn as_slice(&self) -> &[D3D12_RESOURCE_BARRIER] {
        std::slice::from_ref(&self.barrier)
    }
}

impl Drop for OwnedBarrier {
    fn drop(&mut self) {
        // SAFETY: the winning union variant is the one constructed above (a transition barrier
        // holds a transition struct, a UAV barrier holds a UAV struct); each owns exactly one
        // `AddRef`. `ptr::read` duplicates the `ManuallyDrop`, whose contents are then dropped
        // explicitly, and the outer barrier has no `Drop` of its own.
        unsafe {
            if self.barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
                let transition =
                    ManuallyDrop::into_inner(std::ptr::read(&self.barrier.Anonymous.Transition));
                drop(ManuallyDrop::into_inner(transition.pResource));
            } else {
                let uav = ManuallyDrop::into_inner(std::ptr::read(&self.barrier.Anonymous.UAV));
                drop(ManuallyDrop::into_inner(uav.pResource));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Draw-state cache
// ---------------------------------------------------------------------------

/// The bound draw state and its `setPipeline` fast-path key.
///
/// The oracle's fast path compared the PSO pointer only, which silently skipped the root
/// signature after a foreign dispatch. The key here is `(root signature, PSO, topology)` and
/// [`Self::invalidate`] is the only way to drop it — called by
/// [`CommandContext::rebind_own_draw_state`] and by [`ForeignDispatch`] on drop.
#[derive(Debug, Default)]
pub struct DrawState {
    current_pipeline: Option<Arc<GraphicsPipeline>>,
    cached: Option<BoundState>,
    heaps_bound: bool,
    /// The pipeline-derived constants `push_descriptors` used to recompute on every draw.
    push_plan: Option<PushPlan>,
    /// The last SRV table staged in this list, for the repeated-texture draw pattern.
    srv_cache: SrvTableCache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BoundState {
    root_signature: *const c_void,
    pso: *const c_void,
    topology: PrimitiveTopology,
}

impl DrawState {
    /// Whether our descriptor heap is currently bound.
    pub const fn heaps_bound(&self) -> bool {
        self.heaps_bound
    }

    /// The pipeline whose vertex strides and table layout are current.
    pub fn current_pipeline(&self) -> Option<&Arc<GraphicsPipeline>> {
        self.current_pipeline.as_ref()
    }

    /// Drop every cached binding: the next `set_pipeline`/`push_descriptors` re-issues the
    /// D3D12 calls this cache exists to skip.
    pub fn invalidate(&mut self) {
        self.current_pipeline = None;
        self.cached = None;
        self.heaps_bound = false;
        self.push_plan = None;
        self.srv_cache = SrvTableCache::default();
    }
}

/// The largest binding table [`PushPlan`] caches. A pipeline with more bindings falls back to the
/// per-draw validation path, which is exactly what every push did before the plan existed.
const MAX_PUSH_BINDINGS: usize = 24;
/// The largest SRV sequence the per-list descriptor reuse cache keys.
const MAX_CACHED_SRVS: usize = 8;

/// The constant part of one pipeline's `pushDescriptors` contract.
///
/// Every field is a pure function of [`GraphicsPipeline`], so computing it once in `set_pipeline`
/// removes three binding-class scans, the count arithmetic and a `PushTableLayout` construction
/// from each of the frame's draws. The per-draw class check itself stays: it is what turns a
/// mismatched Java binding table into a typed error instead of a wrong descriptor slot.
#[derive(Debug, Clone, Copy)]
struct PushPlan {
    layout: PushTableLayout,
    classes: [BindingClass; MAX_PUSH_BINDINGS],
    class_len: usize,
    srv_table: Option<u32>,
    uav_table: Option<u32>,
}

impl PushPlan {
    /// Derive the plan, or `None` when the pipeline must use the full per-draw validation path
    /// (more than [`MAX_PUSH_BINDINGS`] bindings, a CBV/layout disagreement, or a layout overflow).
    fn for_pipeline(pipeline: &GraphicsPipeline) -> Option<Self> {
        let declared = pipeline.description().bindings();
        if declared.len() > MAX_PUSH_BINDINGS {
            return None;
        }
        let mut classes = [BindingClass::ConstantBuffer; MAX_PUSH_BINDINGS];
        let mut cbv = 0u32;
        let mut srv = 0u32;
        let mut uav = 0u32;
        for (index, binding) in declared.iter().enumerate() {
            let class = binding.kind.class();
            classes[index] = class;
            match class {
                BindingClass::ConstantBuffer => cbv += 1,
                BindingClass::Texture
                | BindingClass::TexelBuffer
                | BindingClass::StructuredBuffer => srv += 1,
                BindingClass::StorageBuffer => uav += 1,
            }
        }
        let root = pipeline.layout();
        if cbv != root.cbv_count {
            return None;
        }
        let layout = PushTableLayout::new(
            srv,
            uav,
            pipeline.extra_srv_registers().len() as u32,
            pipeline.extra_uav_registers().len() as u32,
        )
        .ok()?;
        Some(Self {
            layout,
            classes,
            class_len: declared.len(),
            srv_table: root.srv_table,
            uav_table: root.uav_table,
        })
    }
}

/// One list's last staged SRV table: `(srv_count, extra_srv, views, first slot)`.
///
/// Vanilla's terrain draws repeat the same atlas/lightmap/overlay views for every chunk section,
/// so staging the identical descriptors again per draw is pure cost. A ring slot is only ever
/// written once per list (the bump allocator never returns to an earlier slot), so a cached table
/// stays byte-identical for the list's lifetime. [`DrawState::invalidate`] clears the cache at
/// `begin` (a new list selects a new ring section), so a cached slot can never outlive its
/// content. UAV tables are deliberately not cached (their barriers are per draw).
#[derive(Debug, Clone, Copy)]
struct SrvTableCache {
    valid: bool,
    srv_count: u32,
    extra_srv: u32,
    /// `(descriptor gpu handle, backing resource)` per SRV. The resource id makes a heap-slot
    /// reuse by a different texture a miss; a view's descriptor is immutable for its lifetime.
    views: [Option<(u64, ResourceId)>; MAX_CACHED_SRVS],
    first_slot: u32,
}

impl Default for SrvTableCache {
    fn default() -> Self {
        Self {
            valid: false,
            srv_count: 0,
            extra_srv: 0,
            views: [None; MAX_CACHED_SRVS],
            first_slot: 0,
        }
    }
}

impl SrvTableCache {
    /// The cached table's first slot when `layout` and the texture-view sequence match it exactly.
    fn matches(&self, layout: PushTableLayout, bindings: &[DrawBinding<'_>]) -> Option<u32> {
        if !self.valid
            || layout.uav_count() != 0
            || layout.extra_uav_count() != 0
            || layout.srv_count() + layout.extra_srv_count() == 0
            || self.srv_count != layout.srv_count()
            || self.extra_srv != layout.extra_srv_count()
            || self.srv_count as usize > MAX_CACHED_SRVS
        {
            return None;
        }
        let mut index = 0usize;
        for binding in bindings {
            if let DrawBinding::Texture { view, .. } = binding {
                if index >= self.srv_count as usize
                    || self.views[index] != Some((view.gpu_handle().ptr, view.resource()))
                {
                    return None;
                }
                index += 1;
            }
        }
        if index != self.srv_count as usize {
            return None;
        }
        Some(self.first_slot)
    }

    fn store(&mut self, layout: PushTableLayout, bindings: &[DrawBinding<'_>], first_slot: u32) {
        if layout.uav_count() != 0
            || layout.extra_uav_count() != 0
            || layout.srv_count() as usize > MAX_CACHED_SRVS
        {
            self.valid = false;
            return;
        }
        let mut index = 0usize;
        for binding in bindings {
            if let DrawBinding::Texture { view, .. } = binding {
                if index >= MAX_CACHED_SRVS {
                    self.valid = false;
                    return;
                }
                self.views[index] = Some((view.gpu_handle().ptr, view.resource()));
                index += 1;
            }
        }
        self.srv_count = layout.srv_count();
        self.extra_srv = layout.extra_srv_count();
        self.first_slot = first_slot;
        self.valid = index as u32 == layout.srv_count();
    }
}

/// The must-call wrapper around a foreign (FFX/provider) dispatch.
///
/// `ffxDispatch` leaves *its* root signature and descriptor heap bound; the historical result
/// was a `DEVICE_HUNG` with wild UAV writes (`AGENTS.md` §6). The oracle fixed it with the
/// must-call `rebindOwnDrawState` function and a comment *not* to copy the code into each FFX
/// call site. This guard is that call made structural: it holds the only mutable borrow of
/// the draw state while the provider runs and invalidates it on drop, including on `?`/panic.
///
/// ```no_run
/// # use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
/// # fn ffi_uses(ctx: &mut CommandContext) {
/// let guard = ForeignDispatch::begin(ctx);
/// let _list = guard.command_list();
/// // ... call the provider with the raw list pointer ...
/// drop(guard); // restores our draw state
/// # }
/// # ffi_uses(unimplemented!());
/// ```
#[derive(Debug)]
pub struct ForeignDispatch<'a> {
    draw: &'a mut DrawState,
    list: Option<ID3D12GraphicsCommandList>,
}

impl<'a> ForeignDispatch<'a> {
    /// Enter a foreign dispatch: snapshot the list and borrow the draw state.
    pub fn begin(context: &'a mut CommandContext) -> Self {
        let list = context.open_list_clone();
        Self {
            draw: &mut context.draw,
            list,
        }
    }

    /// The command list the provider should record into (`None` when no list is open).
    pub fn command_list(&self) -> Option<&ID3D12GraphicsCommandList> {
        self.list.as_ref()
    }
}

impl Drop for ForeignDispatch<'_> {
    fn drop(&mut self) {
        self.draw.invalidate();
        counter!("gpu.cmd.rebind").inc();
    }
}

// ---------------------------------------------------------------------------
// Command context
// ---------------------------------------------------------------------------

/// Counters for one [`CommandContext`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandStats {
    /// Lists begun.
    pub lists_begun: u64,
    /// Lists closed by `end`.
    pub lists_ended: u64,
    /// `ExecuteCommandLists` calls.
    pub submits: u64,
    /// Empty submits (no open list; the oracle skips execution, 2772-2775).
    pub empty_submits: u64,
    /// Transition barriers encoded.
    pub transition_barriers: u64,
    /// UAV barriers encoded.
    pub uav_barriers: u64,
    /// `Copy*` calls recorded.
    pub copies: u64,
    /// Bytes of buffer copies.
    pub copy_bytes: u64,
    /// Repacked compact-to-legalled texture uploads.
    pub repacked_uploads: u64,
    /// Clear calls.
    pub clears: u64,
    /// Render passes begun.
    pub render_passes: u64,
    /// Draw calls.
    pub draws: u64,
    /// `ExecuteIndirect` draws recorded (indexed, non-indexed and counted).
    pub indirect_draws: u64,
    /// Compute dispatches.
    pub dispatches: u64,
    /// `push_descriptors` calls.
    pub descriptor_pushes: u64,
    /// Descriptors written into the ring.
    pub descriptors_written: u64,
    /// `setPipeline` fast-path hits.
    pub pipeline_fast_paths: u64,
    /// Draw-state invalidations (`rebindOwnDrawState` and its guard).
    pub rebinds: u64,
    /// Deferred objects released by `flush_deletes`.
    pub deletes_flushed: u64,
}

impl CommandStats {
    /// One-line summary for evidence.
    pub fn summary(&self) -> String {
        format!(
            "lists={}/{} submits={} empty={} barriers={} uav_barriers={} copies={} bytes={} \
             repacks={} clears={} passes={} draws={} indirect={} dispatches={} pushes={} \
             descriptors={} fastpaths={} rebinds={} deletes={}",
            self.lists_begun,
            self.lists_ended,
            self.submits,
            self.empty_submits,
            self.transition_barriers,
            self.uav_barriers,
            self.copies,
            self.copy_bytes,
            self.repacked_uploads,
            self.clears,
            self.render_passes,
            self.draws,
            self.indirect_draws,
            self.dispatches,
            self.descriptor_pushes,
            self.descriptors_written,
            self.pipeline_fast_paths,
            self.rebinds,
            self.deletes_flushed
        )
    }
}

/// A bound colour attachment.
#[derive(Debug, Clone, Copy)]
pub struct ColorAttachment<'a> {
    /// The attachment texture.
    pub texture: &'a Texture,
    /// Mip slice to bind.
    pub mip: u32,
    /// Clear colour, or `None` for LOAD.
    pub clear: Option<[f32; 4]>,
}

impl<'a> ColorAttachment<'a> {
    /// Bind mip 0 with LOAD.
    pub const fn new(texture: &'a Texture) -> Self {
        Self {
            texture,
            mip: 0,
            clear: None,
        }
    }

    /// Bind a specific mip slice.
    pub const fn with_mip(mut self, mip: u32) -> Self {
        self.mip = mip;
        self
    }

    /// Clear the attachment before the pass.
    pub const fn with_clear(mut self, color: [f32; 4]) -> Self {
        self.clear = Some(color);
        self
    }
}

/// A bound depth attachment.
#[derive(Debug, Clone, Copy)]
pub struct DepthAttachment<'a> {
    /// The depth texture.
    pub texture: &'a Texture,
    /// Mip slice to bind.
    pub mip: u32,
    /// Clear hint, or `None` for LOAD (the reverse-Z pre-clear must survive, oracle 3651-3666).
    pub clear: Option<ClearHint>,
}

impl<'a> DepthAttachment<'a> {
    /// Bind mip 0 with LOAD.
    pub const fn new(texture: &'a Texture) -> Self {
        Self {
            texture,
            mip: 0,
            clear: None,
        }
    }

    /// Bind a specific mip slice.
    pub const fn with_mip(mut self, mip: u32) -> Self {
        self.mip = mip;
        self
    }

    /// Clear the attachment with `hint`.
    pub const fn with_clear(mut self, hint: ClearHint) -> Self {
        self.clear = Some(hint);
        self
    }
}

/// A structured-buffer binding for [`CommandContext::dispatch_compute`].
#[derive(Debug, Clone, Copy)]
pub struct ComputeBinding<'a> {
    /// The buffer.
    pub buffer: &'a Buffer,
    /// First element.
    pub offset: u64,
    /// Element count.
    pub count: u64,
    /// Structure stride in bytes (`StrideBytes`, never derived from a height).
    pub stride: StrideBytes,
}

impl<'a> ComputeBinding<'a> {
    /// A binding over `count` elements starting at element `offset`.
    pub const fn new(buffer: &'a Buffer, offset: u64, count: u64, stride: StrideBytes) -> Self {
        Self {
            buffer,
            offset,
            count,
            stride,
        }
    }

    /// The byte span `(offset_bytes, length_bytes)` of the view.
    fn byte_span(&self) -> Result<(u64, u64), CommandError> {
        let stride = u64::from(self.stride.get());
        let first = self
            .offset
            .checked_mul(stride)
            .ok_or(CommandError::InvalidBinding {
                op: "dispatch_compute",
                kind: "SRV/UAV",
                index: 0,
                reason: "element offset overflows",
            })?;
        let length = self
            .count
            .checked_mul(stride)
            .ok_or(CommandError::InvalidBinding {
                op: "dispatch_compute",
                kind: "SRV/UAV",
                index: 0,
                reason: "element count overflows",
            })?;
        Ok((first, length))
    }
}

/// One anchored attachment, kept for the end-of-pass `COMMON` restore.
#[derive(Debug)]
struct ActiveAttachment {
    id: ResourceId,
    shape: ResourceShape,
    heap: HeapKind,
    initial_state: ResourceState,
    raw: ID3D12Resource,
}

/// The W2 command context: one recording list at a time on a three-slot ring.
#[derive(Debug)]
pub struct CommandContext {
    sync: CommandSync,
    queue_fence: ID3D12Fence,
    ring: CommandRing,
    list_open: bool,
    in_render_pass: bool,
    submits: u64,
    last_submit: FenceTicket,
    tracker: ResourceStateTracker,
    /// Direct-mapped `ResourceId -> last state` mirror of the tracker for the draw path.
    ///
    /// A `HashMap` lookup per transition is small next to a barrier, but the draw path performs a
    /// same-state transition per CBV per draw (~5 per terrain draw), where it is the only work.
    /// The cache is cleared at list begin/end and updated by every state change (including the
    /// render-pass attachment restore), so it can never disagree with the tracker.
    state_cache: [Option<(ResourceId, ResourceState)>; STATE_CACHE_SLOTS],
    resources: HashMap<ResourceId, ID3D12Resource>,
    frame_views: FrameViewAllocator,
    draw_heap: Option<Arc<DrawHeap>>,
    draw: DrawState,
    active_colors: Vec<ActiveAttachment>,
    active_depth: Option<ActiveAttachment>,
    copy_scratch: CopyScratch,
    retire: RetireQueue<Retired>,
    stats: CommandStats,
}

impl CommandContext {
    /// Create the ring (three allocators + three lists + the queue-fence clone).
    pub fn new(device: &Device, sync: CommandSync) -> Result<Self, CommandError> {
        // The session's `dx12GetFenceValue` token is `queue_fence_value() + 1`; make that value
        // follow the device fence even when another context (the DXR smoke probe, a pass helper)
        // submitted through its own `CommandSync` since this session's last submit. Without this
        // attachment the token can already be complete before this context's list executes, so
        // `awaitCompletion` returns early and the Java self-test reads a zeroed READBACK buffer.
        sync.attach_device_counter(device.fence().values());
        let ring = CommandRing::create(device)?;
        // The queue fence is cloned as a raw interface so `flush_deletes` can read the completed
        // value without holding a `&Device` (the oracle reads `gCtx.queueFence` directly).
        let queue_fence = device.fence().raw().clone();
        diag!(
            Level::Debug,
            "[dx12-cmd] context created: ring={RING_SLOTS} queue_fence=0 open_lists={}",
            sync.open_lists()
        );
        Ok(Self {
            sync,
            queue_fence,
            ring,
            list_open: false,
            in_render_pass: false,
            submits: 0,
            last_submit: FenceTicket::new(0),
            tracker: ResourceStateTracker::new(),
            state_cache: [None; STATE_CACHE_SLOTS],
            resources: HashMap::new(),
            frame_views: FrameViewAllocator::new(),
            draw_heap: None,
            draw: DrawState::default(),
            active_colors: Vec::new(),
            active_depth: None,
            copy_scratch: CopyScratch::default(),
            retire: RetireQueue::new(),
            stats: CommandStats::default(),
        })
    }

    /// The shared open-list/fence state.
    pub const fn sync(&self) -> &CommandSync {
        &self.sync
    }

    /// The context's own deferred-delete queue.
    pub const fn retire_queue(&self) -> &RetireQueue<Retired> {
        &self.retire
    }

    /// Counters.
    pub const fn stats(&self) -> CommandStats {
        self.stats
    }

    /// Whether a list is open.
    pub const fn is_open(&self) -> bool {
        self.list_open
    }

    /// Whether a render pass is open.
    pub const fn is_in_render_pass(&self) -> bool {
        self.in_render_pass
    }

    /// The ring slot the next submit will use.
    pub fn current_slot(&self) -> usize {
        self.ring.current
    }

    /// The fence ticket of the last submission (0 before the first).
    pub const fn last_submit(&self) -> FenceTicket {
        self.last_submit
    }

    /// Number of submissions this context made.
    pub const fn submits(&self) -> u64 {
        self.submits
    }

    /// The lazily created draw descriptor ring.
    pub fn draw_heap(&self) -> Option<&Arc<DrawHeap>> {
        self.draw_heap.as_ref()
    }

    /// Share a descriptor ring with another context (W6's render thread).
    ///
    /// The next list begin binds it; the ring owner is responsible for `begin_frame` ordering.
    pub fn set_draw_heap(&mut self, heap: Arc<DrawHeap>) {
        self.draw_heap = Some(heap);
        self.draw.heaps_bound = false;
        // The cached SRV table's slots belong to the previous heap; a later push must stage
        // against the new heap instead of binding the old slot numbers on it.
        self.draw.srv_cache = SrvTableCache::default();
    }

    /// The open list as an owned reference.
    ///
    /// The clone is one `AddRef`; it buys a borrow that does not borrow `self`, which the
    /// recording methods need because they mutate the tracker, the descriptor ring and the
    /// counters while the list call is in flight.
    fn require_list(&self, op: &'static str) -> Result<ID3D12GraphicsCommandList, CommandError> {
        if !self.list_open {
            return Err(CommandError::NoOpenList { op });
        }
        Ok(self.ring.list().clone())
    }

    /// Validate that a list is open without cloning the COM interface.
    ///
    /// The recording methods that only *check* the list (state transitions, descriptors) do not
    /// need an owned reference; an `AddRef`/`Release` pair per transition was measurable on the
    /// draw path (several transitions per draw).
    fn require_open(&self, op: &'static str) -> Result<(), CommandError> {
        if self.list_open {
            Ok(())
        } else {
            Err(CommandError::NoOpenList { op })
        }
    }

    fn open_list_clone(&self) -> Option<ID3D12GraphicsCommandList> {
        if self.list_open {
            Some(self.ring.list().clone())
        } else {
            None
        }
    }

    // -- lifecycle ---------------------------------------------------------

    /// Begin recording on `submits % 3`, waiting that slot's own last submission.
    pub fn begin(&mut self, device: &Device) -> Result<(), CommandError> {
        if self.list_open {
            return Ok(());
        }
        let slot = ring_slot(self.submits);
        self.ring.current = slot;
        let wait_for = self.ring.slot().last_fence;
        self.begin_with_wait(device, wait_for)
    }

    /// Begin recording after waiting for `wait_for_value` (the oracle's
    /// `beginCommandListWithWait`).
    pub fn begin_with_wait(
        &mut self,
        device: &Device,
        wait_for_value: u64,
    ) -> Result<(), CommandError> {
        if self.list_open {
            return Ok(());
        }
        // Per-frame debug-layer drain: the oracle's `dumpInfoQueueMessages()` at list begin.
        let _ = device.drain_info_queue();
        if wait_for_value > 0 {
            self.wait_queue_fence(device, wait_for_value, "beginCommandListWithWait")?;
        }
        // SAFETY: the allocator is live and its previous submission (if any) has completed
        // because of the wait above; the list belongs to this allocator.
        unsafe {
            self.ring.slot().allocator.Reset().map_err(|error| {
                CommandError::Gpu(GpuError::hresult("ID3D12CommandAllocator::Reset", &error))
            })?;
        }
        // SAFETY: allocator and list are live and no other list references this allocator; the
        // reset leaves the list in the recording state.
        unsafe {
            self.ring
                .list()
                .Reset(&self.ring.slot().allocator, None::<&ID3D12PipelineState>)
                .map_err(|error| {
                    CommandError::Gpu(GpuError::hresult(
                        "ID3D12GraphicsCommandList::Reset",
                        &error,
                    ))
                })?;
        }
        self.list_open = true;
        self.in_render_pass = false;
        self.sync.begin_list();
        self.tracker.begin_list();
        self.state_cache = [None; STATE_CACHE_SLOTS];
        self.frame_views.begin_list();
        self.resources.clear();
        self.copy_scratch.begin_list();
        self.draw.invalidate();
        self.active_colors.clear();
        self.active_depth = None;
        self.stats.lists_begun += 1;
        counter!("gpu.cmd.lists.begun").inc();
        // Bind the draw descriptor ring up front when one exists, like the oracle's
        // `SetDescriptorHeaps(drawHeap)` at list begin (2696-2697). A lazily created ring binds
        // at its first push instead.
        let heap = self.draw_heap.clone();
        if let Some(heap) = heap {
            heap.begin_frame(self.sync.queue_fence_value());
            let heaps = [Some(heap.raw().clone())];
            // SAFETY: the heap is live and shader-visible; the slice outlives the call.
            unsafe { self.ring.list().SetDescriptorHeaps(&heaps) };
            self.draw.heaps_bound = true;
        }
        diag!(
            Level::Debug,
            "[dx12-cmd] list-begin submits={} slot={} wait={} open_lists={}",
            self.submits,
            self.ring.current,
            wait_for_value,
            self.sync.open_lists()
        );
        Ok(())
    }

    /// Close the list: restore tracked resources to `COMMON`, retire the staging blocks, close.
    pub fn end(&mut self) -> Result<(), CommandError> {
        if !self.list_open {
            return Ok(());
        }
        // The tracker drains its state and returns every resource to COMMON. RENDER_TARGET and
        // DEPTH_WRITE do not decay when a list completes, which is why this restore is
        // mandatory (2713-2739; skipping it produced a per-frame validation ERROR and a TDR).
        let barriers = self.tracker.finish_list();
        self.state_cache = [None; STATE_CACHE_SLOTS];
        for barrier in barriers {
            let Some(raw) = self.resources.get(&barrier.resource()).cloned() else {
                diag!(
                    Level::Warn,
                    "[dx12-cmd] end-of-list barrier for untracked resource {} skipped",
                    barrier.resource()
                );
                counter!("gpu.cmd.barrier.untracked").inc();
                continue;
            };
            self.encode_barrier(barrier, &raw)?;
        }
        // Retire the packed-copy blocks *before* Close and before the open-list count drops:
        // the list being closed still references them, so the sentinel applies and the
        // back-fill happens once every list is submitted (oracle 2740-2742, 1940-1946).
        let blocks = self.copy_scratch.take_blocks();
        for block in blocks {
            self.retire(Retired::Buffer(block));
        }
        // SAFETY: the list is open and owned by this context.
        unsafe { self.ring.list().Close() }.map_err(|error| {
            CommandError::Gpu(GpuError::hresult(
                "ID3D12GraphicsCommandList::Close",
                &error,
            ))
        })?;
        self.list_open = false;
        self.in_render_pass = false;
        self.stats.lists_ended += 1;
        let open = self.sync.end_list();
        counter!("gpu.cmd.lists.ended").inc();
        diag!(
            Level::Debug,
            "[dx12-cmd] list-end open_lists={open} pending={}",
            self.retire.len()
        );
        Ok(())
    }

    /// Close and submit, then signal the queue fence and return its ticket.
    ///
    /// Nothing waits on the GPU here (the oracle's submit is non-blocking too); the caller
    /// waits with [`Self::wait_for_fence`] or records the ticket for the surface.
    pub fn submit(&mut self, device: &Device) -> Result<FenceTicket, CommandError> {
        if !self.list_open {
            // `ExecuteCommandLists` on a closed list would re-execute the previous submission
            // (legal D3D12, wrong behaviour), so an empty frame submits nothing (2772-2775).
            self.stats.empty_submits += 1;
            counter!("gpu.cmd.submits.empty").inc();
            diag!(
                Level::Info,
                "[dx12-cmd] submitCommandList: no open list — skip execute (empty frame)"
            );
            return Ok(FenceTicket::new(self.sync.queue_fence_value()));
        }
        self.end()?;
        // SAFETY: the list is closed (safe to execute) and owned by this context.
        let list: ID3D12CommandList =
            self.ring.list().cast().map_err(|error| {
                CommandError::Gpu(GpuError::hresult("cast command list", &error))
            })?;
        let lists = [Some(list)];
        // SAFETY: `ExecuteCommandLists` only enqueues; both interfaces are live.
        unsafe { device.queue().raw().ExecuteCommandLists(&lists) };
        let value = match device.fence().signal_next(device.queue()) {
            Ok(value) => value,
            Err(error) => {
                return Err(self.submit_failure(device, "submitCommandList.Signal", error));
            }
        };
        self.submits += 1;
        self.ring.slot_mut().last_fence = value;
        self.sync.update_queue_fence(value);
        self.last_submit = FenceTicket::new(value);
        self.stats.submits += 1;
        counter!("gpu.cmd.submits").inc();
        if value % SUBMIT_LOG_INTERVAL == 1 {
            diag!(
                Level::Info,
                "[dx12-cmd] submitCommandList: frame={value} queue_fence={}",
                self.sync.queue_fence_value()
            );
        }
        diag!(
            Level::Debug,
            "[dx12-cmd] submit done v={value} qf={}",
            self.sync.queue_fence_value()
        );
        Ok(FenceTicket::new(value))
    }

    /// Wait for `ticket` with a bounded timeout; a timeout is a [`GpuError::FenceTimeout`] and
    /// logs the oracle's grep-able `waitFence: TIMEOUT` line.
    pub fn wait_for_fence(
        &self,
        device: &Device,
        ticket: FenceTicket,
        timeout: Option<Duration>,
    ) -> Result<(), CommandError> {
        match device
            .fence()
            .wait(ticket.value(), timeout.or(Some(COMMAND_WAIT_TIMEOUT)))
        {
            Ok(()) => Ok(()),
            Err(error) => {
                if let GpuError::FenceTimeout {
                    value, completed, ..
                } = &error
                {
                    counter!("gpu.cmd.fence.timeout").inc();
                    diag!(
                        Level::Error,
                        "waitFence: TIMEOUT value={value} completed={completed}"
                    );
                }
                Err(CommandError::Gpu(error))
            }
        }
    }

    /// Wait for this context's last submission (teardown primitive).
    pub fn wait_idle(&self, device: &Device) -> Result<(), CommandError> {
        if self.submits == 0 {
            return Ok(());
        }
        self.wait_for_fence(device, self.last_submit, Some(COMMAND_WAIT_TIMEOUT))
    }

    fn wait_queue_fence(
        &self,
        device: &Device,
        value: u64,
        op: &'static str,
    ) -> Result<(), CommandError> {
        match device.fence().wait(value, Some(COMMAND_WAIT_TIMEOUT)) {
            Ok(()) => Ok(()),
            Err(error) => {
                if let GpuError::FenceTimeout {
                    value, completed, ..
                } = &error
                {
                    counter!("gpu.cmd.fence.timeout").inc();
                    diag!(
                        Level::Error,
                        "waitFence: TIMEOUT value={value} completed={completed}"
                    );
                }
                diag!(Level::Error, "[dx12-cmd] {op}: fence wait failed: {error}");
                Err(CommandError::Gpu(error))
            }
        }
    }

    fn submit_failure(&self, device: &Device, site: &'static str, error: GpuError) -> CommandError {
        if error.is_device_lost() {
            if let Some(hr) = error.hr() {
                let report = device.report_device_lost(site, hr);
                diag!(Level::Error, "[dx12-cmd] {report}");
            }
        }
        CommandError::Gpu(error)
    }

    // -- deferred deletes --------------------------------------------------

    /// Queue `object` for release once the GPU is done with it.
    pub fn retire(&mut self, object: Retired) -> u64 {
        let required = self.retire.retire(object, &self.sync);
        counter!("gpu.cmd.retire").inc();
        if required == FENCE_BLOCKED_BY_OPEN_LIST {
            counter!("gpu.cmd.retire.blocked").inc();
        }
        required
    }

    /// Release every deferred object the GPU has finished with; returns the released values.
    ///
    /// Call this after present (the oracle's post-present `flushPendingDeletes`, 7252) and in
    /// teardown. It never waits: an unfinished entry simply stays queued.
    pub fn flush_deletes(&mut self) -> Vec<Retired> {
        // SAFETY: the fence interface is live for the lifetime of the context.
        let completed = unsafe { self.queue_fence.GetCompletedValue() };
        let released = self.retire.flush(completed, &self.sync);
        if !released.is_empty() {
            self.stats.deletes_flushed += released.len() as u64;
            counter!("gpu.cmd.deletes.flushed").add(released.len() as u64);
            diag!(
                Level::Debug,
                "[dx12-cmd] flushPendingDeletes: released={} pending={} completed={completed}",
                released.len(),
                self.retire.len()
            );
        }
        released
    }

    /// Release everything unconditionally; the caller guarantees the GPU is idle.
    pub fn drain_deletes(&mut self) -> Vec<Retired> {
        self.retire.drain_all()
    }

    /// Tear the context down: close a stray list, wait for the last submission, release.
    ///
    /// The oracle's `destroyCommandEncoder` (2563-2590): wait the per-context fence, release
    /// the open-list count, flush the deferred queue.
    pub fn destroy(mut self, device: &Device) -> Result<(), CommandError> {
        // Retire the staging blocks first; if the list is still open they are referenced by it.
        for block in self.copy_scratch.take_blocks() {
            self.retire(Retired::Buffer(block));
        }
        let mut wait_error = None;
        if self.submits > 0 {
            if let Err(error) = self.wait_idle(device) {
                diag!(
                    Level::Error,
                    "[dx12-cmd] destroyCommandEncoder: fence wait FAILED: {error}"
                );
                wait_error = Some(error);
            }
        }
        if self.list_open {
            // A list that was never submitted cannot be referenced by the GPU; closing it and
            // releasing the count is the oracle's destroy path (2581-2586).
            // SAFETY: the list is open and owned by this context.
            let _ = unsafe { self.ring.list().Close() };
            self.list_open = false;
            self.sync.end_list();
            diag!(
                Level::Info,
                "[dx12-cmd] destroyCommandEncoder: open list closed, open_lists={}",
                self.sync.open_lists()
            );
        }
        let pending = self.retire.len();
        let released = self.drain_deletes();
        if !released.is_empty() {
            self.stats.deletes_flushed += released.len() as u64;
        }
        drop(released);
        diag!(
            Level::Info,
            "[dx12-cmd] context destroyed: pending_at_destroy={pending} dropped={} submits={}",
            self.stats.deletes_flushed,
            self.submits
        );
        match wait_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    // -- transitions -------------------------------------------------------

    fn track(&mut self, id: ResourceId, raw: &ID3D12Resource) {
        self.resources.entry(id).or_insert_with(|| raw.clone());
    }

    fn encode_barrier(
        &mut self,
        barrier: Barrier,
        raw: &ID3D12Resource,
    ) -> Result<(), CommandError> {
        let list = self.require_list("ResourceBarrier")?;
        let record = match barrier.kind() {
            BarrierKind::Transition => OwnedBarrier::transition(
                raw,
                barrier.before(),
                barrier.after(),
                barrier.subresource(),
            ),
            BarrierKind::Uav => OwnedBarrier::uav(raw),
        };
        // SAFETY: the barrier owns its resource reference for the duration of the call and the
        // list is open.
        unsafe { list.ResourceBarrier(record.as_slice()) };
        match barrier.kind() {
            BarrierKind::Transition => {
                self.stats.transition_barriers += 1;
                counter!("gpu.cmd.barrier.transition").inc();
            }
            BarrierKind::Uav => {
                self.stats.uav_barriers += 1;
                counter!("gpu.cmd.barrier.uav").inc();
            }
        }
        // `record` drops here and releases the AddRef it took for the call.
        drop(record);
        Ok(())
    }

    fn transition(
        &mut self,
        id: ResourceId,
        shape: ResourceShape,
        heap: HeapKind,
        initial_state: ResourceState,
        raw: &ID3D12Resource,
        target: ResourceUse,
    ) -> Result<(), CommandError> {
        self.require_open("transition")?;
        let to = target.state();
        let cache_slot = (id.get() as usize) & (STATE_CACHE_SLOTS - 1);
        if let Some((cached, state)) = self.state_cache[cache_slot] {
            if cached == id && state == to {
                // The tracker is the authority; this mirror only skips its lookup when the last
                // transition of this resource (in this list) already reached `to`.
                return Ok(());
            }
        }
        self.track(id, raw);
        let request = TransitionRequest {
            resource: id,
            shape,
            heap,
            initial_state,
            target,
        };
        let outcome = self.tracker.transition(request)?;
        if let TransitionOutcome::Barrier(barrier) = outcome {
            self.encode_barrier(barrier, raw)?;
        }
        if heap.allows_transition() {
            self.state_cache[cache_slot] = Some((id, to));
        } else {
            self.state_cache[cache_slot] = None;
        }
        Ok(())
    }

    /// Transition `texture` to `target`, emitting one barrier unless it is already there.
    ///
    /// The oracle's `transitionTextureTo`/`transitionTo` (2388-2484): the tracker is the only
    /// source of the `StateBefore` value and a same-state transition is suppressed.
    pub fn transition_texture(
        &mut self,
        texture: &Texture,
        target: ResourceUse,
    ) -> Result<(), CommandError> {
        let initial = ResourceState::COMMON;
        self.transition(
            texture.id(),
            texture.shape(),
            HeapKind::Default,
            initial,
            texture.raw(),
            target,
        )
    }

    /// Transition `buffer` to `target`; a no-op for UPLOAD/READBACK heaps (the S3 guard lives
    /// in [`ResourceStateTracker`]).
    pub fn transition_buffer(
        &mut self,
        buffer: &Buffer,
        target: ResourceUse,
    ) -> Result<(), CommandError> {
        let initial = buffer.initial_state();
        self.transition(
            buffer.id(),
            ResourceShape::Buffer,
            buffer.heap(),
            initial,
            buffer.raw(),
            target,
        )
    }

    /// Insert a UAV barrier for `buffer` (write-after-write / write-after-read visibility).
    pub fn uav_barrier(&mut self, buffer: &Buffer) -> Result<(), CommandError> {
        let list = self.require_list("uav_barrier")?;
        let _ = self.tracker.uav_barrier(buffer.id());
        let record = OwnedBarrier::uav(buffer.raw());
        // SAFETY: the list is open and the barrier owns its resource reference for the call.
        unsafe { list.ResourceBarrier(record.as_slice()) };
        drop(record);
        self.stats.uav_barriers += 1;
        counter!("gpu.cmd.barrier.uav").inc();
        Ok(())
    }

    // -- buffers -----------------------------------------------------------

    /// `CopyBufferRegion` with the oracle's `COPY_SOURCE`/`COPY_DEST` transitions.
    pub fn copy_buffer_to_buffer(
        &mut self,
        source: &Buffer,
        source_offset: u64,
        destination: &Buffer,
        destination_offset: u64,
        size: u64,
    ) -> Result<(), CommandError> {
        const OP: &str = "copyBufferToBuffer";
        let list = self.require_list(OP)?;
        if size == 0 {
            return Err(CommandError::ZeroCopy { op: OP });
        }
        if size % 4 != 0 || source_offset % 4 != 0 || destination_offset % 4 != 0 {
            let (field, value) = if size % 4 != 0 {
                ("size", size)
            } else if source_offset % 4 != 0 {
                ("srcOffset", source_offset)
            } else {
                ("dstOffset", destination_offset)
            };
            return Err(CommandError::UnalignedCopy {
                op: OP,
                field,
                value,
                alignment: 4,
            });
        }
        check_range(OP, source_offset, size, source.size())?;
        check_range(OP, destination_offset, size, destination.size())?;
        self.transition_buffer(source, ResourceUse::CopySource)?;
        self.transition_buffer(destination, ResourceUse::CopyDest)?;
        // SAFETY: both ranges were bounds-checked and the list is open.
        unsafe {
            list.CopyBufferRegion(
                destination.raw(),
                destination_offset,
                source.raw(),
                source_offset,
                size,
            )
        };
        // A DEFAULT-heap destination must not stay in COPY_DEST: the next frame reads it as a
        // vertex/index buffer and would see the copy state (3028-3037).
        if destination.heap() == HeapKind::Default {
            self.transition_buffer(destination, ResourceUse::VertexOrConstant)?;
        }
        self.stats.copies += 1;
        self.stats.copy_bytes += size;
        counter!("gpu.cmd.copy.buffer").inc();
        Ok(())
    }

    // -- texture copies ----------------------------------------------------

    /// Upload a compact source buffer region into a texture subresource.
    ///
    /// The destination subresource is `(mip, layer)`; 3D textures pass `layer` as the copy's
    /// `z`. A legal compact source is copied with one `CopyTextureRegion`; an unaligned one is
    /// repacked into the context's staging ring first (the S5 fix).
    #[allow(clippy::too_many_arguments)]
    pub fn copy_buffer_to_texture(
        &mut self,
        device: &Device,
        source: &mut Buffer,
        source_offset: u64,
        source_width: u32,
        source_height: u32,
        destination: &Texture,
        mip: u32,
        layer: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), CommandError> {
        const OP: &str = "copyBufferToTexture";
        self.require_list(OP)?;
        let (subresource, z) = self.subresource_of(OP, destination, mip, layer)?;
        self.check_region(OP, destination, mip, x, y, width, height)?;
        let format = DxgiFormat::try_from_dxgi(destination.dxgi_format().0 as u32)?;
        let request = BufferToTextureRequest {
            format,
            copy_width: width,
            copy_height: height,
            source_width,
            source_height,
            source_offset,
            source_size: source.size(),
            staging_offset: 0,
        };
        let plan = UploadPlan::plan(request)?;
        self.transition_buffer(source, ResourceUse::CopySource)?;
        self.transition_texture(destination, ResourceUse::CopyDest)?;
        match plan {
            UploadPlan::SingleCopy(footprint) => {
                let location = placed_footprint(source.raw(), &footprint);
                let target = subresource_location(destination.raw(), subresource);
                // SAFETY: the footprint came from the planner (256/512 aligned) and the copy
                // region was validated against the mip.
                unsafe {
                    self.ring
                        .list()
                        .CopyTextureRegion(&target, x, y, z, &location, None)
                };
            }
            UploadPlan::Repack(first_pass) => {
                let (index, staging_offset) = self
                    .copy_scratch
                    .reserve(device, first_pass.staging_bytes())?;
                let replanned = UploadPlan::plan(BufferToTextureRequest {
                    staging_offset,
                    ..request
                })?;
                let UploadPlan::Repack(repack) = replanned else {
                    // The offset only changed the placement decision; a single copy from the
                    // *source* is still legal, which the planner would have chosen first.
                    return Err(CommandError::Footprint(
                        FootprintError::MisalignedStagingOffset {
                            offset: staging_offset,
                            alignment: COPY_SCRATCH_ALIGNMENT,
                        },
                    ));
                };
                {
                    // Map both buffers for the CPU repack. A UPLOAD heap carries MAP_WRITE, not
                    // MAP_READ, and the oracle read the source through the mapping it held
                    // (`Map(0, &readRange, ...)`, 3326-3345); the write mapping is the same
                    // pointer, so the rows are copied from it before anything is submitted.
                    let mut staging = self.copy_scratch.block(index).map(
                        MapAccess::Write,
                        0,
                        staging_offset + repack.staging_bytes(),
                    )?;
                    let source_bytes = source.map(MapAccess::Write, 0, source.size())?;
                    repack.repack_into(source_bytes.as_slice(), staging.as_mut_slice())?;
                }
                let footprint = repack.footprint();
                let location =
                    placed_footprint(self.copy_scratch.block_ref(index).raw(), &footprint);
                let target = subresource_location(destination.raw(), subresource);
                // SAFETY: the staging block outlives the list (it is retired at `end`) and the
                // footprint is the planner's legal one.
                unsafe {
                    self.ring
                        .list()
                        .CopyTextureRegion(&target, x, y, z, &location, None)
                };
                self.stats.repacked_uploads += 1;
                counter!("gpu.cmd.copy.repack").inc();
                diag!(
                    Level::Debug,
                    "[dx12-cmd] copyBufferToTexture packed-copy repack rows={} row_bytes={} \
                     pitch={} scratch_off={staging_offset}",
                    repack.rows(),
                    repack.row_bytes(),
                    repack.dest_row_pitch()
                );
            }
        }
        // Explicit COMMON restore: an explicit COPY_DEST does not decay on list completion, and
        // the next list assumes COMMON as the before state (3455-3457).
        self.transition_texture(destination, ResourceUse::Common)?;
        self.stats.copies += 1;
        counter!("gpu.cmd.copy.to_texture").inc();
        Ok(())
    }

    /// Read a texture subresource region back into a buffer.
    ///
    /// Warning: the compact per-row path is the oracle's documented S5 residual — its
    /// footprint `RowPitch`/`Offset` are not 256/512 aligned because the client allocates the
    /// readback buffer compact. It is kept bit-identical so readback layouts do not change;
    /// the one-time warning below is the evidence trail (`copyTextureToBuffer`, 3484-3506).
    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_buffer(
        &mut self,
        source: &Texture,
        mip: u32,
        layer: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        destination: &Buffer,
        destination_offset: u64,
    ) -> Result<(), CommandError> {
        const OP: &str = "copyTextureToBuffer";
        self.require_list(OP)?;
        let (subresource, _) = self.subresource_of(OP, source, mip, layer)?;
        self.check_region(OP, source, mip, x, y, width, height)?;
        let format = DxgiFormat::try_from_dxgi(source.dxgi_format().0 as u32)?;
        let plan = ReadbackPlan::plan(TextureToBufferRequest {
            format,
            width,
            height,
            buffer_offset: destination_offset,
            buffer_size: destination.size(),
        })?;
        self.transition_texture(source, ResourceUse::CopySource)?;
        self.transition_buffer(destination, ResourceUse::CopyDest)?;
        let source_location = subresource_location(source.raw(), subresource);
        if !plan.is_spec_legal() {
            note_unaligned_readback(format, width, height, plan.row_bytes(), destination_offset);
        }
        for copy in plan.copies() {
            let location = placed_footprint(destination.raw(), &copy.dest);
            let top = y + copy.source_y;
            let bottom = top + copy.dest.height;
            let source_box = D3D12_BOX {
                left: x,
                top,
                front: 0,
                right: x + copy.dest.width,
                bottom,
                back: 1,
            };
            // SAFETY: the plan validated the destination span against the buffer and the box
            // against the mip region.
            unsafe {
                self.ring.list().CopyTextureRegion(
                    &location,
                    0,
                    0,
                    0,
                    &source_location,
                    Some(&source_box),
                )
            };
        }
        self.transition_texture(source, ResourceUse::Common)?;
        self.stats.copies += 1;
        self.stats.copy_bytes += u64::from(plan.row_bytes()) * u64::from(height);
        counter!("gpu.cmd.copy.to_buffer").inc();
        Ok(())
    }

    /// Copy a region between two textures of the same format and mip.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_texture(
        &mut self,
        source: &Texture,
        destination: &Texture,
        mip: u32,
        layer: u32,
        source_x: u32,
        source_y: u32,
        destination_x: u32,
        destination_y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), CommandError> {
        const OP: &str = "copyTextureToTexture";
        self.require_list(OP)?;
        if source.dxgi_format() != destination.dxgi_format() {
            return Err(CommandError::FormatMismatch {
                op: OP,
                src: source.description().format().ordinal(),
                dst: destination.description().format().ordinal(),
            });
        }
        let (source_subresource, _) = self.subresource_of(OP, source, mip, layer)?;
        let (destination_subresource, _) = self.subresource_of(OP, destination, mip, layer)?;
        self.check_region(OP, source, mip, source_x, source_y, width, height)?;
        self.check_region(
            OP,
            destination,
            mip,
            destination_x,
            destination_y,
            width,
            height,
        )?;
        self.transition_texture(source, ResourceUse::CopySource)?;
        self.transition_texture(destination, ResourceUse::CopyDest)?;
        let source_location = subresource_location(source.raw(), source_subresource);
        let destination_location = subresource_location(destination.raw(), destination_subresource);
        let source_box = D3D12_BOX {
            left: source_x,
            top: source_y,
            front: 0,
            right: source_x + width,
            bottom: source_y + height,
            back: 1,
        };
        // SAFETY: both regions were validated against the same mip of same-format textures.
        unsafe {
            self.ring.list().CopyTextureRegion(
                &destination_location,
                destination_x,
                destination_y,
                0,
                &source_location,
                Some(&source_box),
            )
        };
        self.transition_texture(source, ResourceUse::Common)?;
        self.transition_texture(destination, ResourceUse::Common)?;
        self.stats.copies += 1;
        counter!("gpu.cmd.copy.texture").inc();
        Ok(())
    }

    fn subresource_of(
        &self,
        op: &'static str,
        texture: &Texture,
        mip: u32,
        layer: u32,
    ) -> Result<(u32, u32), CommandError> {
        let mips = texture.mip_levels();
        let layers = texture.depth_or_layers();
        if mip >= mips || layer >= layers {
            return Err(CommandError::SubresourceOutOfBounds {
                op,
                mip,
                layer,
                mips,
                layers,
            });
        }
        if texture.is_volume() {
            Ok((mip, layer))
        } else {
            Ok((subresource_index(mip, layer, mips), 0))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_region(
        &self,
        op: &'static str,
        texture: &Texture,
        mip: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), CommandError> {
        if width == 0 || height == 0 {
            return Err(CommandError::ZeroCopy { op });
        }
        let mip_width = (texture.width() >> mip).max(1);
        let mip_height = (texture.height() >> mip).max(1);
        if x + width > mip_width || y + height > mip_height {
            return Err(CommandError::RegionOutOfBounds {
                op,
                x,
                y,
                width,
                height,
                mip_width,
                mip_height,
            });
        }
        Ok(())
    }

    // -- clears ------------------------------------------------------------

    /// Clear a colour texture to `color` (whole attachment).
    ///
    /// The texture's optimized `D3D12_CLEAR_VALUE` is derived at creation from its description
    /// (the single creation path in [`crate::resource`]). A `color` that differs from that hint
    /// still clears correctly, but it loses the fast clear path and the debug layer reports
    /// WARNING 820 (`CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE`) *when recorded as
    /// `ClearRenderTargetView`*. Outside a logical render pass this method therefore performs the
    /// unpaired clear with a one-shot `BeginRenderPass` + `BEGINNING_ACCESS_CLEAR` (arbitrary clear
    /// values are legal there and are not checked against the creation hint), which is
    /// warning-free and writes the same pixels. The mismatch is counted and logged once as
    /// evidence. Use [`Self::clear_color_optimized`] when the target's hint is the value you want.
    pub fn clear_color(
        &mut self,
        device: &Device,
        texture: &Texture,
        color: [f32; 4],
    ) -> Result<(), CommandError> {
        self.clear_color_impl(device, texture, color, None)
    }

    /// Clear one rectangle of a colour texture (the GuiItemAtlas slot path, 3190-3209).
    pub fn clear_color_region(
        &mut self,
        device: &Device,
        texture: &Texture,
        color: [f32; 4],
        rect: ScissorRect,
    ) -> Result<(), CommandError> {
        self.clear_color_impl(device, texture, color, Some(rect))
    }

    /// Clear a colour texture with the optimized clear value it was created with.
    ///
    /// This is the only colour-clear shape that cannot produce WARNING 820: the value is read
    /// from `TextureDescription::clear_hint`, the same value [`crate::resource`] passed to
    /// `CreateCommittedResource`. A texture without a colour hint (non-render-target or a
    /// creation path that derives none) is rejected rather than falling back to an arbitrary
    /// value.
    pub fn clear_color_optimized(
        &mut self,
        device: &Device,
        texture: &Texture,
    ) -> Result<(), CommandError> {
        let Some(color) = optimized_color_clear(texture.description()) else {
            return Err(CommandError::MissingClearHint {
                op: "clearColorTexture(optimized)",
            });
        };
        self.clear_color_impl(device, texture, color, None)
    }

    fn clear_color_impl(
        &mut self,
        device: &Device,
        texture: &Texture,
        color: [f32; 4],
        rect: Option<ScissorRect>,
    ) -> Result<(), CommandError> {
        const OP: &str = "clearColorTexture";
        self.require_list(OP)?;
        if !texture.usage().render_attachment() {
            return Err(CommandError::NotRenderAttachment {
                ordinal: texture.description().format().ordinal(),
            });
        }
        let mismatched = color_clear_matches_hint(texture.description(), color) == Some(false);
        // A full-attachment unpaired clear outside a logical pass can use the warning-free
        // one-shot render pass. Inside one, the OM bindings belong to the open pass and a nested
        // D3D12 render pass is illegal, so the direct clear remains the only option there.
        if mismatched && rect.is_none() && !self.in_render_pass {
            if let Ok(pass) = self.ring.list().cast::<ID3D12GraphicsCommandList4>() {
                let handle = self.frame_views.rtv_for(device, texture, 0)?;
                self.transition_texture(texture, ResourceUse::RenderTarget)?;
                note_clear_value_mismatch_render_pass(texture, color);
                let target = render_pass_color_desc(handle, Some(color), texture.description())?;
                // SAFETY: the RTV belongs to this context's live heap, the list is open and no
                // D3D12 render pass is open; the pass contains only the clear and is ended here.
                unsafe {
                    pass.BeginRenderPass(
                        Some(std::slice::from_ref(&target)),
                        None,
                        D3D12_RENDER_PASS_FLAG_NONE,
                    );
                    pass.EndRenderPass();
                }
                self.stats.clears += 1;
                counter!("gpu.cmd.clear.color").inc();
                return Ok(());
            }
        }
        if mismatched {
            note_clear_value_mismatch(texture, color);
        }
        let handle = self.frame_views.rtv_for(device, texture, 0)?;
        self.transition_texture(texture, ResourceUse::RenderTarget)?;
        let rects = rect.map(|rect| rect_of(OP, rect)).transpose()?;
        // SAFETY: the handle belongs to this context's live RTV heap and the list is open.
        unsafe {
            self.ring.list().ClearRenderTargetView(
                handle,
                &color,
                rects.as_ref().map(std::slice::from_ref),
            )
        };
        self.stats.clears += 1;
        counter!("gpu.cmd.clear.color").inc();
        Ok(())
    }

    /// Clear a depth texture with `hint` (whole attachment).
    pub fn clear_depth(
        &mut self,
        device: &Device,
        texture: &Texture,
        hint: ClearHint,
    ) -> Result<(), CommandError> {
        self.clear_depth_impl(device, texture, hint, None)
    }

    /// Clear one rectangle of a depth texture.
    pub fn clear_depth_region(
        &mut self,
        device: &Device,
        texture: &Texture,
        hint: ClearHint,
        rect: ScissorRect,
    ) -> Result<(), CommandError> {
        self.clear_depth_impl(device, texture, hint, Some(rect))
    }

    fn clear_depth_impl(
        &mut self,
        device: &Device,
        texture: &Texture,
        hint: ClearHint,
        rect: Option<ScissorRect>,
    ) -> Result<(), CommandError> {
        const OP: &str = "clearDepthTexture";
        self.require_list(OP)?;
        let Some(depth) = hint.depth_value() else {
            return Err(CommandError::WrongClearKind { op: OP });
        };
        if texture.shape() != ResourceShape::DepthTexture {
            return Err(CommandError::NotDepthTexture {
                ordinal: texture.description().format().ordinal(),
            });
        }
        let handle = self.frame_views.dsv_for(device, texture, 0)?;
        self.transition_texture(texture, ResourceUse::DepthWrite)?;
        let rects = rect.map(|rect| rect_of(OP, rect)).transpose()?;
        let flags = D3D12_CLEAR_FLAGS(D3D12_CLEAR_FLAG_DEPTH.0 | D3D12_CLEAR_FLAG_STENCIL.0);
        // SAFETY: the handle belongs to this context's live DSV heap and the list is open.
        unsafe {
            self.ring.list().ClearDepthStencilView(
                handle,
                flags,
                depth,
                hint.stencil_value().unwrap_or(0),
                rects.as_ref().map(std::slice::from_ref),
            )
        };
        self.stats.clears += 1;
        counter!("gpu.cmd.clear.depth").inc();
        Ok(())
    }

    // -- render passes -----------------------------------------------------

    /// Begin a render pass: bind attachments, set the viewport/scissor pair, clear on request.
    ///
    /// **The viewport is always the full attachment and the scissor is the render area**
    /// ([`PassViewport::for_attachment`]). That is the 26.4 render-pass contract and the fix
    /// for the GuiItemAtlas 48 px icon (CONTRACTS.md §6); this API has no way to express a
    /// sub-rectangle viewport.
    pub fn begin_render_pass(
        &mut self,
        device: &Device,
        colors: &[ColorAttachment<'_>],
        depth: Option<DepthAttachment<'_>>,
        render_area: Option<ScissorRect>,
    ) -> Result<PassViewport, CommandError> {
        const OP: &str = "beginRenderPass";
        self.require_list(OP)?;
        if self.in_render_pass {
            return Err(CommandError::RenderPassState {
                op: "beginRenderPass: a render pass is already open",
            });
        }
        let attachment_texture = colors
            .first()
            .map(|color| (color.texture, color.mip))
            .or_else(|| depth.as_ref().map(|depth| (depth.texture, depth.mip)));
        let Some((attachment_texture, attachment_mip)) = attachment_texture else {
            return Err(CommandError::EmptyRenderPass);
        };
        // A mip-level attachment (26.4's per-level atlas upload) has to size the viewport from
        // **that level**, not the base texture: with the base size a 16x16 mip pass got a 64x64
        // viewport and only kept the top-left quarter of each sprite, so every distant (mip != 0)
        // surface sampled a wrong atlas level while mip 0 stayed correct.
        let attachment = AttachmentSize::for_mip_level(
            attachment_texture.width(),
            attachment_texture.height(),
            attachment_mip,
        )?;
        let viewport = PassViewport::for_attachment(attachment, render_area)?;
        debug_assert!(viewport.covers_attachment(attachment));

        let d3d_viewport = D3D12_VIEWPORT {
            TopLeftX: viewport.viewport().x(),
            TopLeftY: viewport.viewport().y(),
            Width: viewport.viewport().width(),
            Height: viewport.viewport().height(),
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let d3d_scissor = rect_of(OP, viewport.scissor())?;

        // A clear whose value does not pair with the texture's creation-time optimized clear value
        // is the debug layer's WARNING 820 class (`CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE`).
        // The in-game world pass clears its colour target with the frame's fog/sky colour, which
        // by construction cannot be known at resource creation; no creation-time hint can match
        // it. D3D12 render-pass clears take an arbitrary application clear value and are not
        // subject to the optimized-clear pairing rule, so an unpaired clear is performed by a
        // one-shot `BeginRenderPass` + `BEGINNING_ACCESS_CLEAR` before the real pass recording
        // starts. The requested value still applies (pixels are unchanged); only the warning path
        // changes. Paired clears keep the direct `ClearRenderTargetView` fast path, which is
        // warning-free.
        let color_clear_unpaired = colors.iter().any(|color| {
            color.clear.is_some_and(|clear| {
                color_clear_matches_hint(color.texture.description(), clear) != Some(true)
            })
        });
        let depth_clear_unpaired = depth.as_ref().is_some_and(|depth| {
            depth
                .clear
                .is_some_and(|hint| depth.texture.description().clear_hint() != Some(hint))
        });
        let clear_pass = if color_clear_unpaired || depth_clear_unpaired {
            match self.ring.list().cast::<ID3D12GraphicsCommandList4>() {
                Ok(pass) => Some(pass),
                Err(_) => {
                    note_render_pass_unavailable();
                    None
                }
            }
        } else {
            None
        };
        let use_clear_pass = clear_pass.is_some();

        self.active_colors.clear();
        self.active_depth = None;
        let mut targets: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> = Vec::with_capacity(colors.len());
        let mut pass_targets: Vec<D3D12_RENDER_PASS_RENDER_TARGET_DESC> =
            Vec::with_capacity(colors.len());
        for (index, color) in colors.iter().enumerate() {
            if !color.texture.usage().render_attachment() {
                return Err(CommandError::NotRenderAttachment {
                    ordinal: color.texture.description().format().ordinal(),
                });
            }
            let handle = self.frame_views.rtv_for(device, color.texture, color.mip)?;
            self.transition_texture(color.texture, ResourceUse::RenderTarget)?;
            if let Some(clear) = color.clear {
                let paired =
                    color_clear_matches_hint(color.texture.description(), clear) == Some(true);
                if use_clear_pass && !paired {
                    note_clear_value_mismatch_render_pass(color.texture, clear);
                    pass_targets.push(render_pass_color_desc(
                        handle,
                        Some(clear),
                        color.texture.description(),
                    )?);
                } else {
                    if color_clear_matches_hint(color.texture.description(), clear) == Some(false) {
                        note_clear_value_mismatch(color.texture, clear);
                    }
                    // SAFETY: the handle belongs to this context's live RTV heap.
                    unsafe { self.ring.list().ClearRenderTargetView(handle, &clear, None) };
                }
                self.stats.clears += 1;
                counter!("gpu.cmd.clear.color").inc();
            }
            targets.push(handle);
            self.active_colors.push(ActiveAttachment {
                id: color.texture.id(),
                shape: color.texture.shape(),
                heap: HeapKind::Default,
                initial_state: ResourceState::COMMON,
                raw: color.texture.raw().clone(),
            });
            diag!(
                Level::Debug,
                "[dx12-cmd] pass color[{index}] rtv={:?} mip={} {}x{} fmt={}",
                handle.ptr,
                color.mip,
                color.texture.width(),
                color.texture.height(),
                color.texture.description().format().ordinal()
            );
        }
        let mut depth_pass: Option<D3D12_RENDER_PASS_DEPTH_STENCIL_DESC> = None;
        let depth_handle = match depth {
            None => None,
            Some(depth) => {
                if depth.texture.shape() != ResourceShape::DepthTexture {
                    return Err(CommandError::NotDepthTexture {
                        ordinal: depth.texture.description().format().ordinal(),
                    });
                }
                let handle = self.frame_views.dsv_for(device, depth.texture, depth.mip)?;
                self.transition_texture(depth.texture, ResourceUse::DepthWrite)?;
                if let Some(clear) = depth.clear {
                    let paired = depth.texture.description().clear_hint() == Some(clear);
                    if use_clear_pass && !paired {
                        note_depth_clear_mismatch_render_pass(depth.texture, clear);
                        depth_pass = Some(render_pass_depth_desc(
                            handle,
                            depth.texture.description(),
                            Some(clear),
                        )?);
                    } else {
                        // LOAD keeps the reverse-Z pre-clear (`depthClearFlag == 0`, 3651-3666).
                        let Some(value) = clear.depth_value() else {
                            return Err(CommandError::WrongClearKind { op: OP });
                        };
                        let flags = D3D12_CLEAR_FLAGS(
                            D3D12_CLEAR_FLAG_DEPTH.0 | D3D12_CLEAR_FLAG_STENCIL.0,
                        );
                        // SAFETY: the handle belongs to this context's live DSV heap.
                        unsafe {
                            self.ring.list().ClearDepthStencilView(
                                handle,
                                flags,
                                value,
                                clear.stencil_value().unwrap_or(0),
                                None,
                            )
                        };
                    }
                    self.stats.clears += 1;
                    counter!("gpu.cmd.clear.depth").inc();
                }
                self.active_depth = Some(ActiveAttachment {
                    id: depth.texture.id(),
                    shape: depth.texture.shape(),
                    heap: HeapKind::Default,
                    initial_state: ResourceState::COMMON,
                    raw: depth.texture.raw().clone(),
                });
                Some(handle)
            }
        };
        // SAFETY: every handle belongs to this context's live per-context heaps and the
        // handles/memory stay valid for the list's lifetime.
        let depth_pointer = depth_handle
            .as_ref()
            .map(|handle| handle as *const D3D12_CPU_DESCRIPTOR_HANDLE);
        if let Some(pass) = clear_pass.as_ref() {
            let pass_depth = depth_pass
                .as_ref()
                .map(|desc| desc as *const D3D12_RENDER_PASS_DEPTH_STENCIL_DESC);
            // SAFETY: every RTV/DSV belongs to this context's live per-context heaps, the list is
            // open and is not already in a D3D12 render pass (`in_render_pass` was checked above).
            // The pass contains only the clear: it is ended immediately and the normal
            // `OMSetRenderTargets` path below records the actual rendering outside it, so a later
            // direct clear (prohibited inside a D3D12 render pass) cannot invalidate the list.
            unsafe {
                pass.BeginRenderPass(
                    if pass_targets.is_empty() {
                        None
                    } else {
                        Some(&pass_targets)
                    },
                    pass_depth,
                    D3D12_RENDER_PASS_FLAG_NONE,
                );
                pass.EndRenderPass();
            };
        }
        // SAFETY: every handle belongs to this context's live per-context heaps and the
        // handles/memory stay valid for the list's lifetime.
        unsafe {
            self.ring.list().OMSetRenderTargets(
                targets.len() as u32,
                if targets.is_empty() {
                    None
                } else {
                    Some(targets.as_ptr())
                },
                false,
                depth_pointer,
            )
        };
        // SAFETY: both slices are one element and outlive the call.
        unsafe {
            self.ring.list().RSSetViewports(&[d3d_viewport]);
            self.ring.list().RSSetScissorRects(&[d3d_scissor]);
        }
        self.in_render_pass = true;
        self.stats.render_passes += 1;
        counter!("gpu.cmd.render_pass").inc();
        diag!(
            Level::Debug,
            "[dx12-cmd] pass-begin area={},{} {}x{} depth={}",
            viewport.scissor().x(),
            viewport.scissor().y(),
            viewport.scissor().width(),
            viewport.scissor().height(),
            if self.active_depth.is_some() {
                "yes"
            } else {
                "none"
            }
        );
        Ok(viewport)
    }

    /// End the pass and return every attachment to `COMMON`.
    ///
    /// `RENDER_TARGET`/`DEPTH_WRITE` are not promotable: D3D12 does not decay them when the
    /// list completes, so they are restored explicitly (3713-3754).
    pub fn end_render_pass(&mut self) -> Result<(), CommandError> {
        if !self.in_render_pass {
            return Ok(());
        }
        let colors = std::mem::take(&mut self.active_colors);
        for attachment in colors {
            self.restore_attachment(&attachment)?;
        }
        let depth = self.active_depth.take();
        if let Some(attachment) = depth {
            self.restore_attachment(&attachment)?;
        }
        self.in_render_pass = false;
        diag!(Level::Debug, "[dx12-cmd] pass-end");
        Ok(())
    }

    fn restore_attachment(&mut self, attachment: &ActiveAttachment) -> Result<(), CommandError> {
        let request = TransitionRequest {
            resource: attachment.id,
            shape: attachment.shape,
            heap: attachment.heap,
            initial_state: attachment.initial_state,
            target: ResourceUse::Common,
        };
        if let TransitionOutcome::Barrier(barrier) = self.tracker.transition(request)? {
            self.encode_barrier(barrier, &attachment.raw)?;
        }
        let cache_slot = (attachment.id.get() as usize) & (STATE_CACHE_SLOTS - 1);
        self.state_cache[cache_slot] = Some((attachment.id, ResourceState::COMMON));
        Ok(())
    }

    /// Replace the pass scissor without touching the viewport.
    pub fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), CommandError> {
        let list = self.require_list("setScissor")?;
        let d3d_rect = rect_of("setScissor", rect)?;
        // SAFETY: one-element slice, outlives the call.
        unsafe { list.RSSetScissorRects(&[d3d_rect]) };
        Ok(())
    }

    // -- draw state --------------------------------------------------------

    /// Bind a graphics pipeline for `with_depth` passes.
    ///
    /// The fast path compares `(root signature, PSO, topology)`, not the PSO pointer alone:
    /// after a foreign dispatch the root signature differs even when the PSO is the same, and
    /// skipping the rebind produced a `DEVICE_HUNG` (`AGENTS.md` §6).
    pub fn set_pipeline(
        &mut self,
        pipeline: &Arc<GraphicsPipeline>,
        with_depth: bool,
    ) -> Result<(), CommandError> {
        let list = self.require_list("setPipeline")?;
        let pso = pipeline.pso(with_depth);
        let root = pipeline.root().raw();
        let bound = BoundState {
            root_signature: Interface::as_raw(root),
            pso: Interface::as_raw(pso),
            topology: pipeline.topology(),
        };
        if self.draw.cached == Some(bound) {
            self.draw.current_pipeline = Some(Arc::clone(pipeline));
            self.draw.push_plan = PushPlan::for_pipeline(pipeline);
            self.stats.pipeline_fast_paths += 1;
            return Ok(());
        }
        // D3D12 requires the root signature before any root parameter or draw (5170-5176).
        // SAFETY: all three interfaces are live and the list is open.
        unsafe {
            list.SetGraphicsRootSignature(root);
            list.SetPipelineState(pso);
            // The list starts at UNDEFINED topology; without this call every primitive is
            // dropped (5177-5180).
            list.IASetPrimitiveTopology(pipeline.topology().d3d12());
        }
        self.draw.cached = Some(bound);
        self.draw.current_pipeline = Some(Arc::clone(pipeline));
        self.draw.push_plan = PushPlan::for_pipeline(pipeline);
        counter!("gpu.cmd.pipeline.bound").inc();
        Ok(())
    }

    /// Bind a vertex buffer; the stride comes from the bound pipeline's input layout.
    ///
    /// There is deliberately **no stride argument**: the client's `getVertexSize()` was wrong
    /// and the oracle overrode it from the promoted input layout
    /// (`PORTING-MANIFEST-core.md` §4). A pipeline must be bound first.
    pub fn set_vertex_buffer(
        &mut self,
        slot: u32,
        buffer: &Buffer,
        offset: u64,
    ) -> Result<(), CommandError> {
        let list = self.require_list("setVertexBuffer")?;
        if slot >= crate::pipeline::MAX_VERTEX_SLOTS {
            return Err(CommandError::VertexSlotOutOfRange {
                slot,
                max: crate::pipeline::MAX_VERTEX_SLOTS,
            });
        }
        if offset >= buffer.size() {
            return Err(CommandError::VertexOffsetOutOfBounds {
                offset,
                size: buffer.size(),
            });
        }
        let Some(pipeline) = self.draw.current_pipeline.as_ref() else {
            return Err(CommandError::NoPipeline {
                op: "setVertexBuffer",
            });
        };
        let Some(stride) = pipeline.vertex_stride(slot) else {
            return Err(CommandError::NoPipeline {
                op: "setVertexBuffer (no input element for this slot)",
            });
        };
        let size = buffer.size() - offset;
        let size = u32::try_from(size).map_err(|_| CommandError::ViewTooLarge {
            op: "setVertexBuffer",
            bytes: size,
        })?;
        self.transition_buffer(buffer, ResourceUse::VertexOrConstant)?;
        let view = D3D12_VERTEX_BUFFER_VIEW {
            BufferLocation: buffer.gpu_virtual_address() + offset,
            SizeInBytes: size,
            StrideInBytes: stride,
        };
        // SAFETY: one-element slice, outlives the call; the buffer range was bounds-checked.
        unsafe { list.IASetVertexBuffers(slot, Some(&[view])) };
        diag!(
            Level::Debug,
            "[dx12-cmd] setVertexBuffer slot={slot} size={size} off={offset} stride={stride}"
        );
        Ok(())
    }

    /// Bind an index buffer.
    pub fn set_index_buffer(&mut self, buffer: &Buffer, index32: bool) -> Result<(), CommandError> {
        let list = self.require_list("setIndexBuffer")?;
        let size = u32::try_from(buffer.size()).map_err(|_| CommandError::ViewTooLarge {
            op: "setIndexBuffer",
            bytes: buffer.size(),
        })?;
        self.transition_buffer(buffer, ResourceUse::Index)?;
        let view = D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: buffer.gpu_virtual_address(),
            SizeInBytes: size,
            Format: if index32 {
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
            } else {
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT
            },
        };
        // SAFETY: the view is fully initialised and outlives the call.
        unsafe { list.IASetIndexBuffer(Some(&view)) };
        Ok(())
    }

    /// Ensure the draw descriptor ring exists and is bound; returns it.
    fn ensure_draw_heap(&mut self, device: &Device) -> Result<Arc<DrawHeap>, CommandError> {
        let heap = match self.draw_heap.as_ref() {
            Some(heap) => Arc::clone(heap),
            None => {
                let heap = Arc::new(DrawHeap::oracle(device)?);
                // A lazily created ring has to select this frame's section now; a ring that
                // already existed was advanced by `begin`.
                heap.begin_frame(self.sync.queue_fence_value());
                self.draw_heap = Some(Arc::clone(&heap));
                self.draw.heaps_bound = false;
                heap
            }
        };
        if !self.draw.heaps_bound {
            let heaps = [Some(heap.raw().clone())];
            // SAFETY: the heap is live and shader-visible; the slice outlives the call.
            unsafe { self.ring.list().SetDescriptorHeaps(&heaps) };
            self.draw.heaps_bound = true;
        }
        Ok(heap)
    }

    /// Write the draw's descriptors into the ring and bind the root tables (the C9 contract).
    ///
    /// The binding list must be the pipeline's captured binding table in the same order: the
    /// table slot of the `k`-th SRV is the `k`-th SRV range, which only holds when the order
    /// matches. A mismatch is a hard error (the oracle silently bound the wrong slot).
    ///
    /// This is the fast path. The pipeline-derived plan (layout, class table, root-table indices)
    /// is computed once in `set_pipeline`, and the last staged SRV table is reused when the next
    /// draw binds the same texture views — the vanilla per-chunk-section pattern. Every per-draw
    /// safety check stays: count/class mismatches are still typed errors, every texture is still
    /// transition-tracked, and a UAV table is never reused.
    pub fn push_descriptors(
        &mut self,
        device: &Device,
        bindings: &[DrawBinding<'_>],
    ) -> Result<(), CommandError> {
        const OP: &str = "pushDescriptors";
        if !self.list_open {
            return Err(CommandError::NoOpenList { op: OP });
        }
        let Some(plan) = self.draw.push_plan else {
            // A pipeline with more bindings than the plan caches keeps the full per-draw path.
            return self.push_descriptors_unplanned(device, bindings);
        };
        if bindings.len() != plan.class_len {
            return Err(CommandError::BindingCountMismatch {
                op: OP,
                bindings: bindings.len(),
                declared: plan.class_len,
            });
        }
        for (index, binding) in bindings.iter().enumerate() {
            let expected = plan.classes[index];
            if binding.class() != expected {
                return Err(CommandError::BindingClassMismatch {
                    op: OP,
                    index,
                    expected: binding_class_name(expected),
                    actual: binding_class_name(binding.class()),
                });
            }
        }
        let layout = plan.layout;
        let heap = self.ensure_draw_heap(device)?;
        let srv_total = layout.srv_count() + layout.extra_srv_count();
        let cached_first = if srv_total > 0 {
            self.draw.srv_cache.matches(layout, bindings)
        } else {
            None
        };
        let allocation = if cached_first.is_some() {
            None
        } else {
            Some(heap.reserve(&layout)?)
        };
        let writer = allocation
            .as_ref()
            .map(|_| DescriptorWriter::new(device, heap.descriptor_heap()));
        let skip_srv_copy = cached_first.is_some();
        let mut cbv_index = 0u32;
        let mut srv_index = 0u32;
        let mut uav_index = 0u32;
        let mut uav_buffers: Vec<&Buffer> = Vec::new();
        for binding in bindings {
            match binding {
                DrawBinding::ConstantBuffer { buffer, offset } => {
                    self.transition_buffer(buffer, ResourceUse::VertexOrConstant)?;
                    let address = buffer.gpu_virtual_address() + offset;
                    // A CBV is a root descriptor: its parameter index is the dense CBV index
                    // and it consumes no ring slot (oracle 5307-5350).
                    // SAFETY: the list is open and the address points into a live buffer.
                    unsafe {
                        self.ring
                            .list()
                            .SetGraphicsRootConstantBufferView(cbv_index, address)
                    };
                    cbv_index += 1;
                }
                DrawBinding::Texture { texture, view } => {
                    if !skip_srv_copy {
                        let allocation = allocation
                            .as_ref()
                            .ok_or(CommandError::NoPipeline { op: OP })?;
                        let slot = allocation.slot(srv_index).ok_or(
                            CommandError::BindingCountMismatch {
                                op: OP,
                                bindings: layout.srv_count() as usize,
                                declared: layout.total() as usize,
                            },
                        )?;
                        let writer = writer.as_ref().ok_or(CommandError::NoPipeline { op: OP })?;
                        let source =
                            view.copy_source()
                                .ok_or(DescriptorError::MissingCpuMirror {
                                    slot: HeapSlot::new(slot),
                                })?;
                        writer.copy_from(HeapSlot::new(slot), source)?;
                    }
                    // The state transition is per draw even when the descriptor is reused: a
                    // texture used as an attachment between two pushes must come back to SRV.
                    self.transition_texture(texture, ResourceUse::ShaderRead)?;
                    srv_index += 1;
                }
                DrawBinding::TexelBuffer {
                    buffer,
                    offset,
                    length,
                    format,
                } => {
                    let allocation = allocation
                        .as_ref()
                        .ok_or(CommandError::NoPipeline { op: OP })?;
                    let slot =
                        allocation
                            .slot(srv_index)
                            .ok_or(CommandError::BindingCountMismatch {
                                op: OP,
                                bindings: layout.srv_count() as usize,
                                declared: layout.total() as usize,
                            })?;
                    self.transition_buffer(buffer, ResourceUse::ShaderRead)?;
                    let view = SrvViewDescription::for_texel_buffer(*format, *offset, *length)?;
                    let writer = writer.as_ref().ok_or(CommandError::NoPipeline { op: OP })?;
                    writer.write_buffer_srv(HeapSlot::new(slot), buffer, &view)?;
                    srv_index += 1;
                }
                DrawBinding::StructuredBuffer {
                    buffer,
                    offset,
                    length,
                    stride,
                } => {
                    let allocation = allocation
                        .as_ref()
                        .ok_or(CommandError::NoPipeline { op: OP })?;
                    let slot =
                        allocation
                            .slot(srv_index)
                            .ok_or(CommandError::BindingCountMismatch {
                                op: OP,
                                bindings: layout.srv_count() as usize,
                                declared: layout.total() as usize,
                            })?;
                    self.transition_buffer(buffer, ResourceUse::ShaderRead)?;
                    let view =
                        SrvViewDescription::for_structured_buffer(*stride, *offset, *length)?;
                    let writer = writer.as_ref().ok_or(CommandError::NoPipeline { op: OP })?;
                    writer.write_buffer_srv(HeapSlot::new(slot), buffer, &view)?;
                    srv_index += 1;
                }
                DrawBinding::StorageBuffer {
                    buffer,
                    offset,
                    length,
                    stride,
                } => {
                    let allocation = allocation
                        .as_ref()
                        .ok_or(CommandError::NoPipeline { op: OP })?;
                    let slot = allocation.slot(uav_index + layout.uav_start()).ok_or(
                        CommandError::BindingCountMismatch {
                            op: OP,
                            bindings: layout.uav_count() as usize,
                            declared: layout.total() as usize,
                        },
                    )?;
                    self.transition_buffer(buffer, ResourceUse::UnorderedAccess)?;
                    let view =
                        UavViewDescription::for_structured_buffer(*stride, *offset, *length)?;
                    let writer = writer.as_ref().ok_or(CommandError::NoPipeline { op: OP })?;
                    writer.write_buffer_uav(HeapSlot::new(slot), buffer, &view)?;
                    uav_buffers.push(buffer);
                    uav_index += 1;
                }
            }
        }
        if let (Some(allocation), Some(writer)) = (allocation.as_ref(), writer.as_ref()) {
            // ERROR 690 pair: the reflected registers at the table tail get NULL descriptors in
            // exactly the order the root signature ranges were appended.
            for index in 0..layout.extra_srv_count() {
                let slot = allocation.slot(layout.null_srv_start() + index).ok_or(
                    CommandError::BindingCountMismatch {
                        op: OP,
                        bindings: layout.srv_count() as usize,
                        declared: layout.total() as usize,
                    },
                )?;
                writer.write_null_srv(HeapSlot::new(slot))?;
            }
            for index in 0..layout.extra_uav_count() {
                let slot = allocation.slot(layout.null_uav_start() + index).ok_or(
                    CommandError::BindingCountMismatch {
                        op: OP,
                        bindings: layout.uav_count() as usize,
                        declared: layout.total() as usize,
                    },
                )?;
                writer.write_null_uav(HeapSlot::new(slot))?;
            }
        }
        if srv_total > 0 {
            let Some(table) = plan.srv_table else {
                return Err(CommandError::NoPipeline { op: OP });
            };
            let first = match cached_first {
                Some(slot) => slot,
                None => allocation
                    .as_ref()
                    .ok_or(CommandError::NoPipeline { op: OP })?
                    .first_slot(),
            };
            let gpu = heap.gpu_handle(first)?;
            // SAFETY: the table points inside the ring reservation (or the cached identical
            // reservation) and the heap is bound.
            unsafe { self.ring.list().SetGraphicsRootDescriptorTable(table, gpu) };
        }
        if layout.uav_count() > 0 || layout.extra_uav_count() > 0 {
            let Some(table) = plan.uav_table else {
                return Err(CommandError::NoPipeline { op: OP });
            };
            let allocation = allocation
                .as_ref()
                .ok_or(CommandError::NoPipeline { op: OP })?;
            let first =
                allocation
                    .slot(layout.uav_start())
                    .ok_or(CommandError::BindingCountMismatch {
                        op: OP,
                        bindings: layout.uav_count() as usize,
                        declared: layout.total() as usize,
                    })?;
            let gpu = heap.gpu_handle(first)?;
            // SAFETY: as for the SRV table.
            unsafe { self.ring.list().SetGraphicsRootDescriptorTable(table, gpu) };
            // A UAV write followed by a read in the same list needs an explicit UAV barrier;
            // the state transition does not cover that hazard (5546-5555).
            for buffer in uav_buffers {
                self.uav_barrier(buffer)?;
            }
        }
        if let Some(allocation) = allocation.as_ref() {
            // Only a fully staged table is cacheable; the next draw with the same views reuses
            // this reservation's descriptors and skips the copy and the ring reservation.
            self.draw
                .srv_cache
                .store(layout, bindings, allocation.first_slot());
        }
        self.stats.descriptor_pushes += 1;
        if allocation.is_some() {
            self.stats.descriptors_written += u64::from(layout.total());
        }
        counter!("gpu.cmd.push_descriptors").inc();
        diag!(
            Level::Debug,
            "[dx12-cmd] pushDescriptors bindings={} srv={} uav={} extra=+{}/+{} slots={}..{} \
             reused={}",
            bindings.len(),
            layout.srv_count(),
            layout.uav_count(),
            layout.extra_srv_count(),
            layout.extra_uav_count(),
            cached_first
                .or_else(|| allocation.as_ref().map(|a| a.first_slot()))
                .unwrap_or(0),
            cached_first
                .or_else(|| allocation.as_ref().map(|a| a.first_slot() + layout.total()))
                .unwrap_or(0),
            skip_srv_copy
        );
        Ok(())
    }

    /// The full per-draw path: used for pipelines whose binding table exceeds the cached plan.
    ///
    /// The binding list must be the pipeline's captured binding table in the same order; the
    /// class of every entry is re-derived from the pipeline here. A mismatch is a hard error.
    fn push_descriptors_unplanned(
        &mut self,
        device: &Device,
        bindings: &[DrawBinding<'_>],
    ) -> Result<(), CommandError> {
        const OP: &str = "pushDescriptors";
        self.require_list(OP)?;
        let Some(pipeline) = self.draw.current_pipeline.clone() else {
            return Err(CommandError::NoPipeline { op: OP });
        };
        let declared = pipeline.description().bindings();
        if bindings.len() != declared.len() {
            return Err(CommandError::BindingCountMismatch {
                op: OP,
                bindings: bindings.len(),
                declared: declared.len(),
            });
        }
        for (index, (binding, declared)) in bindings.iter().zip(declared).enumerate() {
            let expected = declared.kind.class();
            if binding.class() != expected {
                return Err(CommandError::BindingClassMismatch {
                    op: OP,
                    index,
                    expected: binding_class_name(expected),
                    actual: binding_class_name(binding.class()),
                });
            }
        }
        let cbv_count = declared
            .iter()
            .filter(|binding| binding.kind.is_constant_buffer())
            .count() as u32;
        let srv_count = declared
            .iter()
            .filter(|binding| binding.kind.is_srv())
            .count() as u32;
        let uav_count = declared
            .iter()
            .filter(|binding| binding.kind.is_uav())
            .count() as u32;
        let extra_srv = pipeline.extra_srv_registers().len() as u32;
        let extra_uav = pipeline.extra_uav_registers().len() as u32;
        if cbv_count != pipeline.layout().cbv_count {
            // The root signature was built from the same binding table, so this can only mean
            // the descriptor and the plan disagree; fail loudly instead of binding slot 0.
            return Err(CommandError::BindingCountMismatch {
                op: OP,
                bindings: cbv_count as usize,
                declared: pipeline.layout().cbv_count as usize,
            });
        }
        let layout = PushTableLayout::new(srv_count, uav_count, extra_srv, extra_uav)?;
        let heap = self.ensure_draw_heap(device)?;
        let allocation = heap.reserve(&layout)?;
        let writer = DescriptorWriter::new(device, heap.descriptor_heap());
        let mut cbv_index = 0u32;
        let mut srv_index = 0u32;
        let mut uav_index = 0u32;
        let mut uav_buffers: Vec<&Buffer> = Vec::new();
        for binding in bindings {
            match binding {
                DrawBinding::ConstantBuffer { buffer, offset } => {
                    self.transition_buffer(buffer, ResourceUse::VertexOrConstant)?;
                    let address = buffer.gpu_virtual_address() + offset;
                    // A CBV is a root descriptor: its parameter index is the dense CBV index
                    // and it consumes no ring slot (oracle 5307-5350).
                    // SAFETY: the list is open and the address points into a live buffer.
                    unsafe {
                        self.ring
                            .list()
                            .SetGraphicsRootConstantBufferView(cbv_index, address)
                    };
                    cbv_index += 1;
                }
                DrawBinding::Texture { texture, view } => {
                    let slot =
                        allocation
                            .slot(srv_index)
                            .ok_or(CommandError::BindingCountMismatch {
                                op: OP,
                                bindings: srv_count as usize,
                                declared: layout.total() as usize,
                            })?;
                    self.transition_texture(texture, ResourceUse::ShaderRead)?;
                    let source = view
                        .copy_source()
                        .ok_or(DescriptorError::MissingCpuMirror {
                            slot: HeapSlot::new(slot),
                        })?;
                    writer.copy_from(HeapSlot::new(slot), source)?;
                    srv_index += 1;
                }
                DrawBinding::TexelBuffer {
                    buffer,
                    offset,
                    length,
                    format,
                } => {
                    let slot =
                        allocation
                            .slot(srv_index)
                            .ok_or(CommandError::BindingCountMismatch {
                                op: OP,
                                bindings: srv_count as usize,
                                declared: layout.total() as usize,
                            })?;
                    self.transition_buffer(buffer, ResourceUse::ShaderRead)?;
                    let view = SrvViewDescription::for_texel_buffer(*format, *offset, *length)?;
                    writer.write_buffer_srv(HeapSlot::new(slot), buffer, &view)?;
                    srv_index += 1;
                }
                DrawBinding::StructuredBuffer {
                    buffer,
                    offset,
                    length,
                    stride,
                } => {
                    let slot =
                        allocation
                            .slot(srv_index)
                            .ok_or(CommandError::BindingCountMismatch {
                                op: OP,
                                bindings: srv_count as usize,
                                declared: layout.total() as usize,
                            })?;
                    self.transition_buffer(buffer, ResourceUse::ShaderRead)?;
                    let view =
                        SrvViewDescription::for_structured_buffer(*stride, *offset, *length)?;
                    writer.write_buffer_srv(HeapSlot::new(slot), buffer, &view)?;
                    srv_index += 1;
                }
                DrawBinding::StorageBuffer {
                    buffer,
                    offset,
                    length,
                    stride,
                } => {
                    let slot = allocation.slot(uav_index + layout.uav_start()).ok_or(
                        CommandError::BindingCountMismatch {
                            op: OP,
                            bindings: uav_count as usize,
                            declared: layout.total() as usize,
                        },
                    )?;
                    self.transition_buffer(buffer, ResourceUse::UnorderedAccess)?;
                    let view =
                        UavViewDescription::for_structured_buffer(*stride, *offset, *length)?;
                    writer.write_buffer_uav(HeapSlot::new(slot), buffer, &view)?;
                    uav_buffers.push(buffer);
                    uav_index += 1;
                }
            }
        }
        // ERROR 690 pair: the reflected registers at the table tail get NULL descriptors in
        // exactly the order the root signature ranges were appended.
        for index in 0..extra_srv {
            let slot = allocation.slot(layout.null_srv_start() + index).ok_or(
                CommandError::BindingCountMismatch {
                    op: OP,
                    bindings: srv_count as usize,
                    declared: layout.total() as usize,
                },
            )?;
            writer.write_null_srv(HeapSlot::new(slot))?;
        }
        for index in 0..extra_uav {
            let slot = allocation.slot(layout.null_uav_start() + index).ok_or(
                CommandError::BindingCountMismatch {
                    op: OP,
                    bindings: uav_count as usize,
                    declared: layout.total() as usize,
                },
            )?;
            writer.write_null_uav(HeapSlot::new(slot))?;
        }
        if srv_count > 0 || extra_srv > 0 {
            let Some(table) = pipeline.layout().srv_table else {
                return Err(CommandError::NoPipeline { op: OP });
            };
            let gpu = heap.gpu_handle(allocation.first_slot())?;
            // SAFETY: the table points inside the freshly written ring reservation and the
            // heap is bound.
            unsafe { self.ring.list().SetGraphicsRootDescriptorTable(table, gpu) };
        }
        if uav_count > 0 || extra_uav > 0 {
            let Some(table) = pipeline.layout().uav_table else {
                return Err(CommandError::NoPipeline { op: OP });
            };
            let first =
                allocation
                    .slot(layout.uav_start())
                    .ok_or(CommandError::BindingCountMismatch {
                        op: OP,
                        bindings: uav_count as usize,
                        declared: layout.total() as usize,
                    })?;
            let gpu = heap.gpu_handle(first)?;
            // SAFETY: as for the SRV table.
            unsafe { self.ring.list().SetGraphicsRootDescriptorTable(table, gpu) };
            // A UAV write followed by a read in the same list needs an explicit UAV barrier;
            // the state transition does not cover that hazard (5546-5555).
            for buffer in uav_buffers {
                self.uav_barrier(buffer)?;
            }
        }
        self.stats.descriptor_pushes += 1;
        self.stats.descriptors_written += u64::from(layout.total());
        counter!("gpu.cmd.push_descriptors").inc();
        diag!(
            Level::Debug,
            "[dx12-cmd] pushDescriptors bindings={} srv={srv_count} uav={uav_count} \
             extra=+{extra_srv}/+{extra_uav} slots={}..{}",
            bindings.len(),
            allocation.first_slot(),
            allocation.first_slot() + layout.total()
        );
        Ok(())
    }

    /// Restore our descriptor heap and invalidate the pipeline fast path after a foreign call.
    ///
    /// This is the oracle's `rebindOwnDrawState` (5145-5155) as a plain must-call function; use
    /// [`ForeignDispatch`] when the call can fail, so the restore cannot be skipped.
    pub fn rebind_own_draw_state(&mut self) {
        self.draw.invalidate();
        self.stats.rebinds += 1;
        counter!("gpu.cmd.rebind").inc();
    }

    /// Draw indexed geometry inside the open render pass.
    pub fn draw_indexed_instanced(
        &mut self,
        index_count: u32,
        instance_count: u32,
        start_index: u32,
        base_vertex: i32,
        start_instance: u32,
    ) -> Result<(), CommandError> {
        self.require_open("drawIndexedInstanced")?;
        if !self.in_render_pass {
            return Err(CommandError::NoRenderPass {
                op: "drawIndexedInstanced",
            });
        }
        // SAFETY: the list is open inside a pass; the arguments are plain integers. The list is
        // borrowed directly (no AddRef/Release pair per draw).
        unsafe {
            self.ring.list().DrawIndexedInstanced(
                index_count,
                instance_count,
                start_index,
                base_vertex,
                start_instance,
            )
        };
        self.stats.draws += 1;
        counter!("gpu.cmd.draws").inc();
        Ok(())
    }

    /// Record a batch of `DrawIndexedInstanced` calls in one command-list pass.
    ///
    /// This is the native half of the ABI v2 `dx12DrawIndexedBatch` export:
    ///
    /// * `cbv_index == None` records plain draws (the 26.4 interleaved `multiDrawIndexed`
    ///   contract, where all state is common).
    /// * `cbv_index == Some(k)` sets root parameter `k` to `cbv_addresses[i]` before draw `i`.
    ///   The 26.4 terrain stream changes exactly one root CBV (`ChunkSection`) per section and
    ///   nothing else, which a single `ExecuteIndirect` cannot express (indirect arguments
    ///   cannot change a root descriptor between records).
    ///
    /// The caller must have bound the pipeline, descriptor heap/table, vertex and index
    /// buffers and pushed the non-varying descriptors. This method touches none of them; it
    /// only sets the varying root CBV and records the draws in order, so PSO/VB/IB state and
    /// every other descriptor stay exactly as the serial path left them.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_indexed_batch(
        &mut self,
        cbv_index: Option<u32>,
        cbv_addresses: &[u64],
        index_counts: &[u32],
        first_indices: &[u32],
        base_vertices: &[i32],
        instance_count: u32,
        first_instance: u32,
    ) -> Result<(), CommandError> {
        self.require_open("drawIndexedBatch")?;
        if !self.in_render_pass {
            return Err(CommandError::NoRenderPass {
                op: "drawIndexedBatch",
            });
        }
        validate_draw_indexed_batch(
            cbv_index,
            cbv_addresses,
            index_counts,
            first_indices,
            base_vertices,
        )?;
        if index_counts.is_empty() {
            return Ok(());
        }
        // A root CBV is a root-signature parameter, not a descriptor slot. Validate it against
        // the pipeline-derived plan when the plan exists so a Java-side index bug is a typed
        // error instead of a D3D12 debug-layer error (or a wrong constant read).
        if let Some(index) = cbv_index {
            if let Some(plan) = self.draw.push_plan {
                let cbv_count = plan.classes[..plan.class_len]
                    .iter()
                    .filter(|class| **class == BindingClass::ConstantBuffer)
                    .count() as u32;
                if index >= cbv_count {
                    return Err(CommandError::BindingCountMismatch {
                        op: "drawIndexedBatch",
                        bindings: index as usize,
                        declared: cbv_count as usize,
                    });
                }
            }
        }
        let list = self.ring.list();
        for i in 0..index_counts.len() {
            if let Some(index) = cbv_index {
                // SAFETY: the address is the bound buffer's GPU virtual address plus the
                // caller-validated offset. The list is open inside the render pass.
                unsafe { list.SetGraphicsRootConstantBufferView(index, cbv_addresses[i]) };
            }
            // SAFETY: the list is open inside the render pass; all arguments are plain integers
            // validated by the caller/bridge.
            unsafe {
                list.DrawIndexedInstanced(
                    index_counts[i],
                    instance_count,
                    first_indices[i],
                    base_vertices[i],
                    first_instance,
                )
            };
            self.stats.draws += 1;
            counter!("gpu.cmd.draws").inc();
        }
        counter!("gpu.cmd.draws.batch").inc();
        diag!(
            Level::Debug,
            "[dx12-cmd] drawIndexedBatch draws={} cbv={:?}",
            index_counts.len(),
            cbv_index
        );
        Ok(())
    }

    /// Draw non-indexed geometry inside the open render pass.
    pub fn draw_instanced(
        &mut self,
        vertex_count: u32,
        instance_count: u32,
        start_vertex: u32,
        start_instance: u32,
    ) -> Result<(), CommandError> {
        self.require_open("drawInstanced")?;
        if !self.in_render_pass {
            return Err(CommandError::NoRenderPass {
                op: "drawInstanced",
            });
        }
        // SAFETY: the list is open inside a pass; the arguments are plain integers.
        unsafe {
            self.ring.list().DrawInstanced(
                vertex_count,
                instance_count,
                start_vertex,
                start_instance,
            )
        };
        self.stats.draws += 1;
        counter!("gpu.cmd.draws").inc();
        Ok(())
    }

    // -- indirect draws ----------------------------------------------------

    /// Record `ExecuteIndirect(DRAW_INDEXED)` inside the open render pass.
    ///
    /// The oracle's `drawIndexedIndirect` (`dx12_device.cpp:5711-5730`): an open command list and
    /// an open render pass are required, `commands` is the argument buffer, the args are read at
    /// `offset` as `draw_count` **20-byte** `D3D12_DRAW_INDEXED_ARGUMENTS` records, and the
    /// buffer is transitioned to `INDIRECT_ARGUMENT` through the tracker before the call (the
    /// end-of-list restore puts it back to `COMMON`).
    ///
    /// D3D12 requires `offset % 4 == 0` and the whole argument range to fit the buffer; both are
    /// typed errors instead of an `ExecuteIndirect` validation error. A `draw_count` of zero
    /// records nothing and returns `Ok` (the D3D12 call would be a no-op).
    pub fn draw_indexed_indirect(
        &mut self,
        device: &Device,
        commands: &Buffer,
        offset: u64,
        draw_count: u32,
    ) -> Result<(), CommandError> {
        self.draw_indirect_impl(
            "drawIndexedIndirect",
            device.command_signatures().indexed(),
            crate::device::DRAW_INDEXED_ARGUMENT_STRIDE,
            commands,
            offset,
            draw_count,
            None,
        )
    }

    /// Record `ExecuteIndirect(DRAW)` inside the open render pass.
    ///
    /// The oracle's `drawIndirect` (`dx12_device.cpp:5755-5768`): the same contract as
    /// [`Self::draw_indexed_indirect`] with **16-byte** `D3D12_DRAW_ARGUMENTS` records and the
    /// non-indexed command signature.
    pub fn draw_indirect(
        &mut self,
        device: &Device,
        commands: &Buffer,
        offset: u64,
        draw_count: u32,
    ) -> Result<(), CommandError> {
        self.draw_indirect_impl(
            "drawIndirect",
            device.command_signatures().non_indexed(),
            crate::device::DRAW_ARGUMENT_STRIDE,
            commands,
            offset,
            draw_count,
            None,
        )
    }

    /// Record `ExecuteIndirect(DRAW_INDEXED)` with a GPU-side count
    /// (`dx12_device.cpp:5732-5753`).
    ///
    /// Both the argument buffer and the count buffer are transitioned to `INDIRECT_ARGUMENT`; the
    /// count buffer must hold one `UINT` at `count_offset` (4-byte aligned). `max_command_count`
    /// bounds how many argument records may execute.
    pub fn draw_indexed_indirect_count(
        &mut self,
        device: &Device,
        commands: &Buffer,
        offset: u64,
        count_buffer: &Buffer,
        count_offset: u64,
        max_command_count: u32,
    ) -> Result<(), CommandError> {
        self.draw_indirect_impl(
            "drawIndexedIndirectCount",
            device.command_signatures().indexed(),
            crate::device::DRAW_INDEXED_ARGUMENT_STRIDE,
            commands,
            offset,
            max_command_count,
            Some((count_buffer, count_offset)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_indirect_impl(
        &mut self,
        op: &'static str,
        signature: &ID3D12CommandSignature,
        stride: u32,
        commands: &Buffer,
        offset: u64,
        draw_count: u32,
        count: Option<(&Buffer, u64)>,
    ) -> Result<(), CommandError> {
        let list = self.require_list(op)?;
        if !self.in_render_pass {
            return Err(CommandError::NoRenderPass { op });
        }
        check_indirect_range(op, "offset", stride, offset, draw_count, commands.size())?;
        if let Some((count_buffer, count_offset)) = count {
            check_indirect_range(op, "countOffset", 4, count_offset, 1, count_buffer.size())?;
        }
        if draw_count == 0 {
            // `ExecuteIndirect` with zero commands is a no-op; skipping it keeps the argument
            // buffer's tracked state untouched.
            counter!("gpu.cmd.indirect.empty").inc();
            return Ok(());
        }
        self.transition_buffer(commands, ResourceUse::IndirectArgument)?;
        if let Some((count_buffer, _)) = count {
            self.transition_buffer(count_buffer, ResourceUse::IndirectArgument)?;
        }
        // The count argument is a borrowed interface: `Param<ID3D12Resource>` for
        // `Option<&ID3D12Resource>` passes NULL for `None`, which is the oracle's `nullptr`.
        let (count_resource, count_offset) = match count {
            Some((count_buffer, count_offset)) => (Some(count_buffer.raw()), count_offset),
            None => (None, 0),
        };
        // SAFETY: the list is open inside a pass, both buffers were range-checked against
        // `stride`, and the signature was created with this device.
        unsafe {
            list.ExecuteIndirect(
                signature,
                draw_count,
                commands.raw(),
                offset,
                count_resource,
                count_offset,
            )
        };
        self.stats.draws += 1;
        self.stats.indirect_draws += 1;
        counter!("gpu.cmd.draws").inc();
        counter!("gpu.cmd.draws.indirect").inc();
        diag!(
            Level::Debug,
            "[dx12-cmd] {op} draws={draw_count} offset={offset} stride={stride} \
             count_buffer={} count_offset={count_offset}",
            if count.is_some() { "yes" } else { "none" }
        );
        Ok(())
    }

    /// Record a compute dispatch with its root constants and per-slot binding table.
    pub fn dispatch_compute(
        &mut self,
        device: &Device,
        pipeline: &ComputePipeline,
        constants: &[u32],
        srvs: &[ComputeBinding<'_>],
        uavs: &[ComputeBinding<'_>],
        groups: [u32; 3],
    ) -> Result<(), CommandError> {
        const OP: &str = "dispatchCompute";
        self.require_list(OP)?;
        let plan = pipeline.plan();
        if srvs.len() as u32 != plan.srv_count() || uavs.len() as u32 != plan.uav_count() {
            return Err(CommandError::BindingCountMismatch {
                op: OP,
                bindings: srvs.len() + uavs.len(),
                declared: (plan.srv_count() + plan.uav_count()) as usize,
            });
        }
        if constants.len() as u32 > plan.const_count() {
            return Err(CommandError::TooManyConstants {
                op: OP,
                count: constants.len() as u32,
                declared: plan.const_count(),
            });
        }
        // The 64-DWORD budget is enforced by the contract type, not by hoping the driver
        // returns a message (`E_INVALIDARG` has none).
        let constant_layout = crate::contracts::RootConstantLayout::new(constants.len() as u32)?;
        let Some(heap) = pipeline.heap() else {
            return Err(CommandError::NoPipeline { op: OP });
        };
        let slot_base = pipeline.slot_base(self.ring.current as u32);
        let writer = DescriptorWriter::new(device, heap);
        for (index, binding) in srvs.iter().enumerate() {
            let (offset, length) = binding.byte_span()?;
            self.check_compute_binding(OP, "SRV", index, binding, offset, length)?;
            self.transition_buffer(binding.buffer, ResourceUse::ShaderRead)?;
            let view = SrvViewDescription::for_structured_buffer(binding.stride, offset, length)?;
            writer.write_buffer_srv(
                HeapSlot::new(slot_base + index as u32),
                binding.buffer,
                &view,
            )?;
        }
        for (index, binding) in uavs.iter().enumerate() {
            let (offset, length) = binding.byte_span()?;
            self.check_compute_binding(OP, "UAV", index, binding, offset, length)?;
            self.transition_buffer(binding.buffer, ResourceUse::UnorderedAccess)?;
            let view = UavViewDescription::for_structured_buffer(binding.stride, offset, length)?;
            writer.write_buffer_uav(
                HeapSlot::new(slot_base + plan.srv_count() + index as u32),
                binding.buffer,
                &view,
            )?;
        }
        let heaps = [Some(heap.raw().clone())];
        // SAFETY: the compute heap is live and shader-visible; the slice outlives the call.
        unsafe { self.ring.list().SetDescriptorHeaps(&heaps) };
        self.draw.heaps_bound = false;
        // SAFETY: the pipeline's root signature and PSO are live; the table points at the
        // freshly written per-slot reservation.
        unsafe {
            self.ring
                .list()
                .SetComputeRootSignature(pipeline.root().raw());
            self.ring.list().SetPipelineState(pipeline.pso());
        }
        if !constant_layout.is_empty() {
            let Some(index) = pipeline.layout().root_constants else {
                return Err(CommandError::NoPipeline { op: OP });
            };
            // SAFETY: the constant slice is exactly `constant_layout` DWORDs, verified above.
            unsafe {
                self.ring.list().SetComputeRoot32BitConstants(
                    index,
                    constant_layout.dword_count(),
                    constants.as_ptr().cast(),
                    0,
                )
            };
        }
        if plan.descriptors_per_slot() > 0 {
            let Some(table) = pipeline.layout().srv_table else {
                return Err(CommandError::NoPipeline { op: OP });
            };
            let gpu = heap.gpu_handle(HeapSlot::new(slot_base))?;
            // SAFETY: the table points into the compute heap's live per-slot reservation.
            unsafe { self.ring.list().SetComputeRootDescriptorTable(table, gpu) };
        }
        // SAFETY: the dispatch arguments are plain integers.
        unsafe { self.ring.list().Dispatch(groups[0], groups[1], groups[2]) };
        // The UAV writes must be visible to whatever reads the buffers next: an explicit UAV
        // barrier per target (5117-5125).
        for binding in uavs {
            self.uav_barrier(binding.buffer)?;
        }
        // The compute dispatch replaced the root signature and descriptor heap; invalidate the
        // draw-state cache exactly like the oracle's tail (5127-5133).
        self.rebind_own_draw_state();
        // The oracle also rebinds its own draw heap immediately (5127-5131). The lazy
        // `push_descriptors` path would restore it too, but a subsequent draw that relies on a
        // root CBV/descriptor table already bound must not observe the compute heap.
        if let Some(draw_heap) = &self.draw_heap {
            let heaps = [Some(draw_heap.raw().clone())];
            // SAFETY: the draw heap is live and shader-visible; the slice outlives the call.
            unsafe { self.ring.list().SetDescriptorHeaps(&heaps) };
            self.draw.heaps_bound = true;
        }
        self.stats.dispatches += 1;
        counter!("gpu.cmd.dispatch").inc();
        diag!(
            Level::Debug,
            "[dx12-cmd] dispatch srv={} uav={} consts={} groups={}x{}x{}",
            plan.srv_count(),
            plan.uav_count(),
            constant_layout.dword_count(),
            groups[0],
            groups[1],
            groups[2]
        );
        Ok(())
    }

    fn check_compute_binding(
        &self,
        op: &'static str,
        kind: &'static str,
        index: usize,
        binding: &ComputeBinding<'_>,
        offset: u64,
        length: u64,
    ) -> Result<(), CommandError> {
        if binding.count == 0 || binding.stride.get() == 0 {
            return Err(CommandError::InvalidBinding {
                op,
                kind,
                index,
                reason: "zero element count or stride",
            });
        }
        if offset.saturating_add(length) > binding.buffer.size() {
            return Err(CommandError::InvalidBinding {
                op,
                kind,
                index,
                reason: "view range exceeds the buffer",
            });
        }
        Ok(())
    }
}

impl Drop for CommandContext {
    fn drop(&mut self) {
        if self.list_open {
            // A list that was never submitted cannot be referenced by the GPU; closing it and
            // releasing the open-list count is the oracle's destroy path (2581-2586).
            // SAFETY: the list is open and owned by this context.
            let _ = unsafe { self.ring.list().Close() };
            self.list_open = false;
            self.sync.end_list();
        }
        let pending = self.retire.len();
        if pending > 0 {
            counter!("gpu.cmd.deletes.dropped_with_context").add(pending as u64);
            diag!(
                Level::Warn,
                "[dx12-cmd] command context dropped with {pending} deferred object(s) still \
                 waiting for the GPU; call destroy(device) or flush after present"
            );
            drop(self.retire.drain_all());
        }
    }
}

fn binding_class_name(class: BindingClass) -> &'static str {
    match class {
        BindingClass::ConstantBuffer => "constant buffer",
        BindingClass::Texture => "texture",
        BindingClass::TexelBuffer => "texel buffer",
        BindingClass::StructuredBuffer => "structured buffer",
        BindingClass::StorageBuffer => "storage buffer",
    }
}

fn check_range(op: &'static str, start: u64, size: u64, limit: u64) -> Result<(), CommandError> {
    let end = start
        .checked_add(size)
        .ok_or(CommandError::RangeOutOfBounds {
            op,
            start,
            end: u64::MAX,
            size: limit,
        })?;
    if end > limit {
        return Err(CommandError::RangeOutOfBounds {
            op,
            start,
            end,
            size: limit,
        });
    }
    Ok(())
}

/// Validate the parallel arrays of one `draw_indexed_batch` call before any native recording.
///
/// This is the CPU-side argument-buffer probe for the ABI v2 batch: a short array, a missing
/// CBV address list or a mismatch is a typed error (the JNI bridge also checks lengths, so a
/// malformed call can never reach `DrawIndexedInstanced`).
fn validate_draw_indexed_batch(
    cbv_index: Option<u32>,
    cbv_addresses: &[u64],
    index_counts: &[u32],
    first_indices: &[u32],
    base_vertices: &[i32],
) -> Result<(), CommandError> {
    const OP: &str = "drawIndexedBatch";
    let count = index_counts.len();
    if first_indices.len() != count || base_vertices.len() != count {
        return Err(CommandError::BindingCountMismatch {
            op: OP,
            bindings: first_indices.len().min(base_vertices.len()),
            declared: count,
        });
    }
    if cbv_index.is_some() && cbv_addresses.len() != count {
        return Err(CommandError::BindingCountMismatch {
            op: OP,
            bindings: cbv_addresses.len(),
            declared: count,
        });
    }
    Ok(())
}

/// Validate one `ExecuteIndirect` argument range.
///
/// D3D12 requires `offset` to be 4-byte aligned; the runtime reads exactly
/// `draw_count * stride` bytes from it, so an offset/count that leaves the buffer is a caller
/// bug the debug layer reports only as a generic `ExecuteIndirect` error. Keeping the rule here
/// makes it a typed [`CommandError`] with the offending numbers.
fn check_indirect_range(
    op: &'static str,
    field: &'static str,
    stride: u32,
    offset: u64,
    draw_count: u32,
    size: u64,
) -> Result<(), CommandError> {
    if offset % 4 != 0 {
        return Err(CommandError::UnalignedIndirect {
            op,
            field,
            value: offset,
            alignment: 4,
        });
    }
    let bytes = u64::from(draw_count).checked_mul(u64::from(stride)).ok_or(
        CommandError::RangeOutOfBounds {
            op,
            start: offset,
            end: u64::MAX,
            size,
        },
    )?;
    check_range(op, offset, bytes, size)
}

fn rect_of(op: &'static str, rect: ScissorRect) -> Result<RECT, CommandError> {
    let to_i32 = |value: u32| i32::try_from(value);
    let (Ok(left), Ok(top), Ok(right), Ok(bottom)) = (
        to_i32(rect.x()),
        to_i32(rect.y()),
        to_i32(rect.end_x()),
        to_i32(rect.end_y()),
    ) else {
        return Err(CommandError::ScissorTooLarge {
            op,
            x: rect.x(),
            y: rect.y(),
            width: rect.width(),
            height: rect.height(),
        });
    };
    Ok(RECT {
        left,
        top,
        right,
        bottom,
    })
}

fn placed_footprint(
    resource: &ID3D12Resource,
    footprint: &crate::footprint::PlacedFootprint,
) -> D3D12_TEXTURE_COPY_LOCATION {
    let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: footprint.offset,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(
                footprint.format.dxgi() as i32
            ),
            Width: footprint.width,
            Height: footprint.height,
            Depth: 1,
            RowPitch: footprint.row_pitch,
        },
    };
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(resource.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: footprint,
        },
    }
}

fn subresource_location(
    resource: &ID3D12Resource,
    subresource: u32,
) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(resource.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: subresource,
        },
    }
}

/// One-shot evidence line for the compact-readback residual (oracle 3497-3506).
fn note_unaligned_readback(
    format: DxgiFormat,
    width: u32,
    height: u32,
    row_bytes: u32,
    offset: u64,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    counter!("gpu.cmd.readback.unaligned").inc();
    evidence(format!(
        "[dx12-cmd] copyTextureToBuffer compact per-row readback ({width}x{height} fmt={} \
         rowBytes={row_bytes} dstOff={offset}) — footprint RowPitch/Offset are NOT 256/512 \
         aligned (S5 UB by spec; needs a padded readback allocation)",
        format.dxgi()
    ));
}

/// The colour value [`TextureDescription`] baked into the optimized clear value at creation.
///
/// `None` when the texture has no colour hint (not a render target, or no hint derived): there
/// is no optimized value to match, so the pairing rule does not apply.
pub fn optimized_color_clear(description: &TextureDescription) -> Option<[f32; 4]> {
    description
        .clear_hint()
        .and_then(|hint: ClearHint| hint.color_value())
}

/// Whether `color` is exactly the optimized clear value of `description`.
///
/// `None` means "no colour hint exists", so nothing can mismatch. `false` means the clear will
/// not take the fast path and the debug layer will report WARNING 820
/// (`CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE`).
///
/// The comparison is bitwise on purpose: D3D12 compares the clear values it was given, so only
/// a bit-identical value is guaranteed to be accepted. `-0.0` therefore counts as a mismatch
/// against a `0.0` hint — a conservative false positive rather than a silent warning.
pub fn color_clear_matches_hint(description: &TextureDescription, color: [f32; 4]) -> Option<bool> {
    let hint = optimized_color_clear(description)?;
    Some(
        hint.iter()
            .zip(color.iter())
            .all(|(hint, value)| hint.to_bits() == value.to_bits()),
    )
}

/// Build the `D3D12_RENDER_PASS_RENDER_TARGET_DESC` for one colour attachment.
///
/// A requested clear becomes `BEGINNING_ACCESS_CLEAR` with that exact value; `None` becomes
/// `BEGINNING_ACCESS_PRESERVE` (LOAD). A render-pass clear takes an arbitrary application clear
/// value and is not checked against the resource's creation-time optimized clear value, so it
/// cannot raise WARNING 820. The ending access is always PRESERVE, so the cleared contents are
/// stored for the draws/copies that follow the one-shot pass.
fn render_pass_color_desc(
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
    color: Option<[f32; 4]>,
    description: &TextureDescription,
) -> Result<D3D12_RENDER_PASS_RENDER_TARGET_DESC, CommandError> {
    let mut beginning = D3D12_RENDER_PASS_BEGINNING_ACCESS::default();
    if let Some(color) = color {
        beginning.Type = D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR;
        beginning.Anonymous.Clear = D3D12_RENDER_PASS_BEGINNING_ACCESS_CLEAR_PARAMETERS {
            ClearValue: D3D12_CLEAR_VALUE {
                Format: description.dxgi_format()?,
                Anonymous: D3D12_CLEAR_VALUE_0 { Color: color },
            },
        };
    } else {
        beginning.Type = D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_PRESERVE;
    }
    Ok(D3D12_RENDER_PASS_RENDER_TARGET_DESC {
        cpuDescriptor: handle,
        BeginningAccess: beginning,
        EndingAccess: D3D12_RENDER_PASS_ENDING_ACCESS {
            Type: D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE,
            ..Default::default()
        },
    })
}

/// Build the depth-stencil part of a render pass.
///
/// `clear = None` is LOAD (PRESERVE), exactly the reverse-Z pre-clear contract the direct path
/// keeps. A clear is DEPTH + STENCIL CLEAR when the format owns a stencil plane, and the stencil
/// plane uses NO_ACCESS when it does not (a CLEAR on an absent plane is invalid).
fn render_pass_depth_desc(
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
    description: &TextureDescription,
    clear: Option<ClearHint>,
) -> Result<D3D12_RENDER_PASS_DEPTH_STENCIL_DESC, CommandError> {
    let format = description.dxgi_format()?;
    let has_stencil = matches!(
        format,
        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D24_UNORM_S8_UINT
            | windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT_S8X24_UINT
    );
    let mut desc = D3D12_RENDER_PASS_DEPTH_STENCIL_DESC {
        cpuDescriptor: handle,
        ..Default::default()
    };
    match clear {
        Some(hint) => {
            let Some(depth) = hint.depth_value() else {
                return Err(CommandError::WrongClearKind {
                    op: "beginRenderPass",
                });
            };
            let stencil = hint.stencil_value().unwrap_or(0);
            let clear_value = D3D12_RENDER_PASS_BEGINNING_ACCESS_CLEAR_PARAMETERS {
                ClearValue: D3D12_CLEAR_VALUE {
                    Format: format,
                    Anonymous: D3D12_CLEAR_VALUE_0 {
                        DepthStencil: D3D12_DEPTH_STENCIL_VALUE {
                            Depth: depth,
                            Stencil: stencil,
                        },
                    },
                },
            };
            desc.DepthBeginningAccess.Type = D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR;
            desc.DepthBeginningAccess.Anonymous.Clear = clear_value;
            if has_stencil {
                desc.StencilBeginningAccess.Type = D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR;
                desc.StencilBeginningAccess.Anonymous.Clear = clear_value;
            } else {
                desc.StencilBeginningAccess.Type =
                    D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_NO_ACCESS;
            }
        }
        None => {
            desc.DepthBeginningAccess.Type = D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_PRESERVE;
            desc.StencilBeginningAccess.Type = if has_stencil {
                D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_PRESERVE
            } else {
                D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_NO_ACCESS
            };
        }
    }
    desc.DepthEndingAccess = D3D12_RENDER_PASS_ENDING_ACCESS {
        Type: D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE,
        ..Default::default()
    };
    desc.StencilEndingAccess = D3D12_RENDER_PASS_ENDING_ACCESS {
        Type: if has_stencil {
            D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE
        } else {
            D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_NO_ACCESS
        },
        ..Default::default()
    };
    Ok(desc)
}

/// One-shot evidence + counter for a clear routed through the render-pass API because its value
/// cannot pair with the creation-time hint.
///
/// The counter is the same `gpu.cmd.clear.color.mismatch` the direct path increments, so the cost
/// stays visible without the debug layer; the evidence line explains that this particular shape
/// is warning-free.
fn note_clear_value_mismatch_render_pass(texture: &Texture, color: [f32; 4]) {
    use std::sync::atomic::{AtomicBool, Ordering};
    counter!("gpu.cmd.clear.color.mismatch").inc();
    counter!("gpu.cmd.clear.color.render_pass").inc();
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let hint = optimized_color_clear(texture.description());
    evidence(format!(
        "[dx12-cmd] clear value {color:?} differs from the optimized clear value {hint:?} of {} \
         — recorded as BeginRenderPass BEGINNING_ACCESS_CLEAR (render-pass clears take an arbitrary \
         value, so the debug layer raises no WARNING 820; the requested value still applies)",
        texture.debug_name()
    ));
}

/// One-shot evidence + counter for a depth clear routed through the render-pass API.
fn note_depth_clear_mismatch_render_pass(texture: &Texture, hint: ClearHint) {
    use std::sync::atomic::{AtomicBool, Ordering};
    counter!("gpu.cmd.clear.depth.mismatch").inc();
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    evidence(format!(
        "[dx12-cmd] depth clear hint {hint:?} differs from the creation-time optimized clear value \
         {:?} of {} — recorded as BeginRenderPass BEGINNING_ACCESS_CLEAR (warning-free by the same \
         render-pass rule)",
        texture.description().clear_hint(),
        texture.debug_name()
    ));
}

/// One-shot evidence for the fallback when the command list is not an
/// `ID3D12GraphicsCommandList4` (it always is on the supported FL 12_2 runtime).
fn note_render_pass_unavailable() {
    use std::sync::atomic::{AtomicBool, Ordering};
    counter!("gpu.cmd.render_pass.unavailable").inc();
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    evidence(
        "[dx12-cmd] ID3D12GraphicsCommandList4 is unavailable; an unpaired clear falls back to \
         ClearRenderTargetView, where the debug layer may report WARNING 820",
    );
}

/// One-shot evidence + counter for a clear whose value differs from the creation-time hint.
///
/// The debug layer's WARNING 820 is invisible without `DX12_DEBUG_LAYER=1`, so this line is the
/// only always-on signal that a clear lost the fast path. The value still applies; only the
/// optimized-clear code path does not.
fn note_clear_value_mismatch(texture: &Texture, color: [f32; 4]) {
    use std::sync::atomic::{AtomicBool, Ordering};
    counter!("gpu.cmd.clear.color.mismatch").inc();
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let hint = optimized_color_clear(texture.description());
    evidence(format!(
        "[dx12-cmd] clear value {color:?} differs from the optimized clear value {hint:?} of {} \
         — ClearRenderTargetView loses the fast path and the debug layer reports WARNING 820 \
         (CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE); use clear_color_optimized for targets \
         created with a hint",
        texture.debug_name()
    ));
}

fn set_command_object_name<T: Interface>(object: &T, name: &str) {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let Ok(object) = object.cast::<ID3D12Object>() else {
        return;
    };
    // SAFETY: `wide` is NUL-terminated and outlives the call; SetName copies the string.
    let _ = unsafe { object.SetName(PCWSTR::from_raw(wide.as_ptr())) };
}

// ---------------------------------------------------------------------------
// The lease-gated end-to-end probe
// ---------------------------------------------------------------------------

/// Fill byte of the uploaded texel row (non-zero so a zeroed readback is detectable).
const SMOKE_FILL: u8 = 0x7F;

/// The R byte an RGBA8_UNORM readback of the clear must contain.
///
/// The probe clears with the texture's **creation-time optimized clear value**
/// ([`CommandContext::clear_color_optimized`]): the single creation path derives it from the
/// render-target flags as [`ClearHint::COLOR_ZERO`], so the byte is 0. Clearing with any other
/// colour (the red this probe used before the WARNING 820 fix) is exactly the mismatch the
/// debug layer reports as `CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE`.
const SMOKE_CLEAR_BYTE: u8 = 0x00;

/// A severity class of one D3D12 debug-layer message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ValidationSeverity {
    /// `D3D12_MESSAGE_SEVERITY_CORRUPTION`.
    Corruption,
    /// `D3D12_MESSAGE_SEVERITY_ERROR`.
    Error,
    /// `D3D12_MESSAGE_SEVERITY_WARNING`.
    Warning,
    /// `D3D12_MESSAGE_SEVERITY_INFO`.
    Info,
    /// `D3D12_MESSAGE_SEVERITY_MESSAGE`.
    Message,
    /// A message whose text carries no severity tag (counted, never a failure).
    Unknown,
}

impl ValidationSeverity {
    /// Upper-case label used in evidence lines.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Corruption => "CORRUPTION",
            Self::Error => "ERROR",
            Self::Warning => "WARNING",
            Self::Info => "INFO",
            Self::Message => "MESSAGE",
            Self::Unknown => "UNKNOWN",
        }
    }

    /// Whether a session containing this message is not clean.
    pub const fn is_failure(self) -> bool {
        matches!(self, Self::Corruption | Self::Error | Self::Warning)
    }
}

/// One debug-layer message classified from the description `ID3D12InfoQueue::GetMessage` stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationMessage {
    /// Classified severity.
    pub severity: ValidationSeverity,
    /// The `[val]` message id when the text carries one.
    pub id: Option<u32>,
    /// The full description.
    pub description: String,
}

impl ValidationMessage {
    /// `SEVERITY#id text` for the probe's evidence line.
    pub fn summary(&self) -> String {
        match self.id {
            Some(id) => format!("{}#{id} {}", self.severity.label(), self.description),
            None => format!("{} {}", self.severity.label(), self.description),
        }
    }
}

/// Severity counts over a set of debug-layer messages.
///
/// Counts are **distinct messages**, not occurrences: the validation sink dedupes repeats into
/// one entry with a count (`sink.rs`), and the probe only needs "did any occur".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValidationCounts {
    /// Distinct corruption-severity messages.
    pub corruption: u32,
    /// Distinct error-severity messages.
    pub error: u32,
    /// Distinct warning-severity messages.
    pub warning: u32,
    /// Distinct info-severity messages (recorded only with `DX12_DEBUG_LAYER_INFO=1`).
    pub info: u32,
    /// Distinct message-severity messages.
    pub message: u32,
    /// Messages whose text carried no severity tag.
    pub unknown: u32,
}

impl ValidationCounts {
    /// Count one message.
    pub fn record(&mut self, severity: ValidationSeverity) {
        match severity {
            ValidationSeverity::Corruption => self.corruption += 1,
            ValidationSeverity::Error => self.error += 1,
            ValidationSeverity::Warning => self.warning += 1,
            ValidationSeverity::Info => self.info += 1,
            ValidationSeverity::Message => self.message += 1,
            ValidationSeverity::Unknown => self.unknown += 1,
        }
    }

    /// Whether the session carried no corruption, error or warning.
    pub const fn is_clean(&self) -> bool {
        self.corruption == 0 && self.error == 0 && self.warning == 0
    }

    /// One-line summary for evidence.
    pub fn summary(&self) -> String {
        format!(
            "corruption={} error={} warning={} info={} message={} unknown={}",
            self.corruption, self.error, self.warning, self.info, self.message, self.unknown
        )
    }
}

/// Classify one stored debug-layer message into `(severity, id)`.
///
/// The runtime appends a bracketed tag to every stored description —
/// `[ EXECUTION WARNING #820: CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE]` or
/// `[ STATE_CREATION ERROR #123: CREATERESOURCE]` — so the tag is searched first and the whole
/// text only as a fallback (some messages carry a `D3D12 WARNING:` prefix instead).
///
/// This exists because `Device::drain_info_queue` returns `(index, description)` only: the
/// `D3D12_MESSAGE_SEVERITY` integer goes to the validation sink and is not exposed.
pub fn classify_validation_message(description: &str) -> (ValidationSeverity, Option<u32>) {
    let tail = description
        .rsplit_once('[')
        .map(|(_, tail)| tail)
        .unwrap_or(description);
    let severity = severity_word(tail)
        .or_else(|| severity_word(description))
        .unwrap_or(ValidationSeverity::Unknown);
    let id = message_id(tail).or_else(|| message_id(description));
    (severity, id)
}

fn severity_word(text: &str) -> Option<ValidationSeverity> {
    for word in text.split(|character: char| !character.is_ascii_alphabetic()) {
        match word {
            "CORRUPTION" => return Some(ValidationSeverity::Corruption),
            "ERROR" => return Some(ValidationSeverity::Error),
            "WARNING" => return Some(ValidationSeverity::Warning),
            "INFO" => return Some(ValidationSeverity::Info),
            "MESSAGE" => return Some(ValidationSeverity::Message),
            _ => {}
        }
    }
    None
}

fn message_id(text: &str) -> Option<u32> {
    // `[ EXECUTION WARNING #820: …]` (runtime tag) or `sev=WARNING id=820 …` (validation sink).
    // `id=` first: a sink line carries it before the description, which may itself contain `#`.
    for marker in ["id=", "#"] {
        let Some(start) = text.find(marker) else {
            continue;
        };
        let digits: String = text[start + marker.len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(id) = digits.parse() {
            return Some(id);
        }
    }
    None
}

/// Drain the device InfoQueue into the probe's validation accounting.
///
/// `Device::drain_info_queue` returns the stored messages and clears the queue (it also records
/// them into the validation sink when no callback is registered), so this is the same per-frame
/// drain the command layer performs, with the samples kept instead of dropped.
/// Parse one validation-sink line body (the part after the `[t=…ms] ` prefix).
///
/// The sink writes `[val] first sev=WARNING id=820 count=1 desc=…`,
/// `[val-count] sev=… id=… count=… desc=…` and (in the final inventory) `[val] sev=… desc=…`.
/// Lines without a severity word (`[val-totals]`, `[val-inventory]`, `[val-session]`) are
/// ignored, and the description is normalised to its `desc=` payload so the three spellings of
/// the same message dedupe to one entry.
fn classify_sink_line(body: &str) -> Option<ValidationMessage> {
    let severity = severity_word(body)?;
    let description = body
        .split_once("desc=")
        .map(|(_, description)| description)
        .unwrap_or(body)
        .to_owned();
    Some(ValidationMessage {
        severity,
        id: message_id(body),
        description,
    })
}

/// Parse a chunk of validation-sink text into messages, deduplicated by
/// `(severity, id, description)`. Returns the number of new messages.
fn absorb_sink_text(text: &str, messages: &mut Vec<ValidationMessage>) -> usize {
    let mut added = 0;
    for line in text.lines() {
        let body = line
            .split_once("ms] ")
            .map(|(_, body)| body)
            .unwrap_or(line);
        let Some(message) = classify_sink_line(body) else {
            continue;
        };
        if messages.contains(&message) {
            continue;
        }
        messages.push(message);
        added += 1;
    }
    added
}

/// The probe's window into the validation sink.
///
/// **Why the sink and not the InfoQueue:** `ID3D12InfoQueue::GetMessage` (through
/// `Device::drain_info_queue`) drops the message's `D3D12_MESSAGE_SEVERITY`, and the stored
/// description does not repeat it either. The captured WARNING 820 from the leased probe run is
/// exactly `ID3D12CommandList::ClearRenderTargetView: The clear values do not match those
/// passed to resource creation. …` — no tag, no id. The sink that the `ID3D12InfoQueue1`
/// callback feeds records `sev=…` and `id=…` and flushes every line, so it is the authoritative
/// channel for "was the session clean".
///
/// The window starts after this process's `[val-session] begin pid=<pid>` line, so earlier
/// sessions in the append-only log (and device-creation messages) are not attributed to the
/// probe.
#[derive(Debug)]
pub struct ValidationTail {
    path: std::path::PathBuf,
    offset: u64,
    messages: Vec<ValidationMessage>,
    infoqueue_samples: u64,
}

impl ValidationTail {
    /// Anchor at the end of this process's validation session.
    ///
    /// `None` means the sink never opened for this process (no debug layer, or the workspace
    /// was not writable) — the caller decides whether that is acceptable.
    pub fn open() -> Option<Self> {
        Self::open_at(redstone_diag::validation_log_path(), std::process::id())
    }

    /// Anchor at the end of `path` when it contains a session line for `pid`.
    ///
    /// The explicit form exists for tests and for a host that keeps its own sink copy; the
    /// shipped probe calls [`Self::open`].
    pub fn open_at(path: impl Into<std::path::PathBuf>, pid: u32) -> Option<Self> {
        let path = path.into();
        let contents = std::fs::read_to_string(&path).ok()?;
        let marker = format!("[val-session] begin pid={pid} ");
        // The marker proves the sink belongs to this process (the log is append-only across
        // runs); the window itself starts at the current end of the file so only what the probe
        // does — resource creation, recording, execution — is attributed to it.
        contents.rfind(&marker)?;
        let offset = contents.len();
        Some(Self {
            path,
            offset: offset as u64,
            messages: Vec::new(),
            infoqueue_samples: 0,
        })
    }

    /// Record how many severity-less samples the InfoQueue drain produced.
    ///
    /// They are counted for evidence only: the drain is also the per-frame queue-bounding call,
    /// and its `(index, description)` pairs cannot say whether a message was a warning or info.
    pub fn note_infoqueue(&mut self, samples: usize) {
        self.infoqueue_samples += samples as u64;
    }

    /// Every message observed in this window, deduplicated.
    pub fn messages(&self) -> &[ValidationMessage] {
        &self.messages
    }

    /// Severity counts of the window.
    pub fn counts(&self) -> ValidationCounts {
        let mut counts = ValidationCounts::default();
        for message in &self.messages {
            counts.record(message.severity);
        }
        counts
    }

    /// Severity-less InfoQueue samples drained in this window (evidence only).
    pub const fn infoqueue_samples(&self) -> u64 {
        self.infoqueue_samples
    }

    /// The sink file being observed.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Read the sink lines appended since the last drain and classify them.
    ///
    /// Only complete lines are consumed; a partial trailing line (a concurrent write) stays for
    /// the next drain.
    pub fn drain(&mut self) -> Vec<ValidationMessage> {
        use std::io::{Read, Seek, SeekFrom};

        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return Vec::new();
        };
        let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        if length <= self.offset {
            return Vec::new();
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        let Some(last_newline) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return Vec::new();
        };
        let complete = &bytes[..=last_newline];
        let before = self.messages.len();
        absorb_sink_text(&String::from_utf8_lossy(complete), &mut self.messages);
        self.offset += complete.len() as u64;
        self.messages[before..].to_vec()
    }
}

/// Evidence of one end-to-end command submission.
#[derive(Debug, Clone)]
pub struct CommandSmokeReport {
    /// Adapter the device is on.
    pub adapter: String,
    /// Queue-fence value the first submission was signalled with.
    pub fence_value: u64,
    /// Byte 0 of the readback after the upload copy (must be [`SMOKE_FILL`]).
    pub uploaded_byte: u8,
    /// Byte 0 of the readback after the clear (must be [`SMOKE_CLEAR_BYTE`]).
    pub cleared_byte: u8,
    /// Counters gathered by the probe.
    pub stats: CommandStats,
    /// Deferred-delete counters observed before teardown.
    pub deletes: RetireStats,
    /// Whether the device had an InfoQueue (the debug layer) during the probe.
    pub validation_on: bool,
    /// Whether the validation sink was located and observed.
    pub validation_sink: bool,
    /// Severity counts from the validation-sink window.
    pub validation: ValidationCounts,
    /// The classified sink messages (empty for a clean session).
    pub validation_messages: Vec<ValidationMessage>,
    /// Severity-less InfoQueue samples drained in the window (evidence only).
    pub infoqueue_samples: u64,
    /// The one-line evidence string.
    pub line: String,
}

/// Record, submit and read back one offscreen texture (the W2 command acceptance probe).
///
/// The probe deliberately touches every C5/C6 mechanic in one small run:
///
/// 1. create a 64x1 RGBA8 render-target texture **and** its optimized clear hint (derived by
///    the single texture-creation path in [`crate::resource`]),
/// 2. upload a 256-byte row from an UPLOAD buffer (a single legal footprint: 256 B pitch, 0
///    offset) and copy it back into a READBACK buffer,
/// 3. clear the texture through the per-context RTV heap **with the creation-time optimized
///    clear value** ([`Self::clear_color_optimized`]), so `ClearRenderTargetView` cannot raise
///    the debug layer's WARNING 820 (the pre-fix probe cleared to red and did),
/// 4. submit, signal the queue fence, wait for the ticket and read one byte,
/// 5. record a second list (the next ring slot) that copies the cleared texture back and
///    verify the clear landed,
/// 6. drain the InfoQueue after each fence wait and **fail** when the session carried any
///    corruption, error or warning (a correct readback is not enough),
/// 7. tear the context down and drain the deferred-delete queue.
///
/// It **submits GPU work**, so it needs the factory GPU lease; `dx12host --command-smoke` and
/// the `#[ignore]` probe are the only callers.
pub fn command_smoke(device: &Device) -> Result<CommandSmokeReport, CommandError> {
    // The validation window opens before the probe creates anything, so a creation-time warning
    // on the probe's own resources is attributed to the probe too. Device-creation messages
    // (raised before this call) are not.
    let validation_on = device.info_queue_available();
    let mut validation_tail = ValidationTail::open();
    if validation_on && validation_tail.is_none() {
        return Err(CommandError::ValidationUnobservable {
            detail: format!(
                "DX12_DEBUG_LAYER=1 but no [val-session] begin line for pid {} in {}",
                std::process::id(),
                redstone_diag::validation_log_path().display()
            ),
        });
    }
    let format = GpuFormat::try_new(6)?; // RGBA8_UNORM
    let usage = TextureUsage::from_raw(
        TextureUsage::RENDER_TARGET.raw() | TextureUsage::COPY_SRC | TextureUsage::COPY_DST,
    );
    let description = TextureDescription::texture_2d(format, 64, 1)?.with_usage(usage)?;
    let texture = Texture::create(device, &description)?;
    let mut staging = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, 256)?,
    )?;
    {
        let mut range = staging.map(MapAccess::Write, 0, 256)?;
        range.as_mut_slice().fill(SMOKE_FILL);
    }
    let mut readback = Buffer::create(
        device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, 256)?,
    )?;

    let sync = CommandSync::new();
    let mut context = CommandContext::new(device, sync)?;

    // List 1 (ring slot 0): upload, readback copy, clear.
    context.begin(device)?;
    context.copy_buffer_to_texture(device, &mut staging, 0, 64, 1, &texture, 0, 0, 0, 0, 64, 1)?;
    context.copy_texture_to_buffer(&texture, 0, 0, 0, 0, 64, 1, &readback, 0)?;
    context.clear_color_optimized(device, &texture)?;
    let first = context.submit(device)?;
    // A failure after `submit` must not bail with GPU work still in flight: `CommandContext`'s
    // Drop releases its allocator/list and `Device::drop` never waits, so releasing the
    // resources now would be the final-release-with-pending-work hazard (debug-layer ERROR 921).
    if let Err(error) = context.wait_for_fence(device, first, None) {
        let _ = context.destroy(device);
        return Err(error);
    }
    let uploaded_byte = read_one_byte(&mut readback)?;
    drain_validation(device, validation_tail.as_mut());

    // List 2 (ring slot 1): copy the cleared texture back and verify the clear.
    context.begin(device)?;
    context.copy_texture_to_buffer(&texture, 0, 0, 0, 0, 64, 1, &readback, 0)?;
    let second = context.submit(device)?;
    if let Err(error) = context.wait_for_fence(device, second, None) {
        let _ = context.destroy(device);
        return Err(error);
    }
    let cleared_byte = read_one_byte(&mut readback)?;
    drain_validation(device, validation_tail.as_mut());
    let stats = context.stats();
    let deletes = context.retire_queue().stats();
    context.destroy(device)?;
    let validation = validation_tail
        .as_ref()
        .map(ValidationTail::counts)
        .unwrap_or_default();
    let validation_messages: Vec<ValidationMessage> = validation_tail
        .as_ref()
        .map(|tail| tail.messages().to_vec())
        .unwrap_or_default();
    let infoqueue_samples = validation_tail
        .as_ref()
        .map(ValidationTail::infoqueue_samples)
        .unwrap_or(0);
    if validation_on && !validation.is_clean() {
        let detail = validation_messages
            .iter()
            .filter(|message| message.severity.is_failure())
            .take(4)
            .map(ValidationMessage::summary)
            .collect::<Vec<_>>()
            .join(" | ");
        evidence(format!(
            "[dx12-cmd] command smoke validation DIRTY: uploaded=0x{uploaded_byte:02X} \
             cleared=0x{cleared_byte:02X} {} detail={detail}",
            validation.summary()
        ));
        return Err(CommandError::ValidationDirty {
            corruption: validation.corruption,
            error: validation.error,
            warning: validation.warning,
            detail,
        });
    }
    let validation_text = if validation_on {
        format!(
            "validation=on sink=yes samples={infoqueue_samples} clean=yes ({})",
            validation.summary()
        )
    } else {
        "validation=off (no InfoQueue; not asserted)".to_owned()
    };
    let line = format!(
        "[dx12-cmd] command smoke ok: adapter=\"{}\" fence={}+{} uploaded=0x{:02X} \
         cleared=0x{:02X} {validation_text} {} gpu_work=1",
        device.adapter_info().name,
        first.value(),
        second.value(),
        uploaded_byte,
        cleared_byte,
        stats.summary()
    );
    evidence(&line);
    Ok(CommandSmokeReport {
        adapter: device.adapter_info().name.clone(),
        fence_value: first.value(),
        uploaded_byte,
        cleared_byte,
        stats,
        deletes,
        validation_on,
        validation_sink: validation_tail.is_some(),
        validation,
        validation_messages,
        infoqueue_samples,
        line,
    })
}

/// Bound the InfoQueue for the frame and let the sink window absorb whatever it recorded.
///
/// The drain comes first: without a registered `ID3D12InfoQueue1` callback the drain itself
/// writes the sink lines, and the tail must see them.
fn drain_validation(device: &Device, tail: Option<&mut ValidationTail>) {
    let samples = device.drain_info_queue();
    if let Some(tail) = tail {
        tail.note_infoqueue(samples.len());
        tail.drain();
    }
}

fn read_one_byte(buffer: &mut Buffer) -> Result<u8, CommandError> {
    let range = buffer.map(MapAccess::Read, 0, 1)?;
    Ok(range.as_slice()[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::ScissorRect;

    /// A retire-queue value that records when it is dropped.
    #[derive(Debug)]
    struct Tracked {
        name: &'static str,
        dropped: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Tracked {
        fn new(name: &'static str, dropped: &Arc<Mutex<Vec<&'static str>>>) -> Self {
            Self {
                name,
                dropped: Arc::clone(dropped),
            }
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.dropped
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(self.name);
        }
    }

    fn dropped_log() -> Arc<Mutex<Vec<&'static str>>> {
        Arc::new(Mutex::new(Vec::new()))
    }

    #[test]
    fn command_sync_tracks_open_lists_and_never_decrements_below_zero() {
        let sync = CommandSync::new();
        assert_eq!(sync.open_lists(), 0);
        assert_eq!(sync.queue_fence_value(), 0);
        assert_eq!(sync.begin_list(), 1);
        assert_eq!(sync.begin_list(), 2);
        assert_eq!(sync.end_list(), 1);
        assert_eq!(sync.end_list(), 0);
        assert_eq!(sync.end_list(), 0, "an unmatched end is a no-op");
        // The queue fence value is monotonic and never moves backwards.
        assert_eq!(sync.update_queue_fence(7), 7);
        assert_eq!(sync.update_queue_fence(3), 7);
        assert_eq!(sync.update_queue_fence(9), 9);
    }

    /// Regression for the intermittent Java `buffer copy readback mismatch at 1`: the session's
    /// fence token must follow submissions made through a *different* `CommandSync` (the DXR
    /// smoke probe, which signals the device fence once before the Java self-test records).
    #[test]
    fn command_sync_mirrors_the_attached_device_fence_counter() {
        let counter = Arc::new(FenceValues::new(0));
        let sync = CommandSync::new();
        assert_eq!(sync.queue_fence_value(), 0, "a bare sync starts at 0");

        sync.attach_device_counter(Arc::clone(&counter));
        assert_eq!(sync.queue_fence_value(), 0);
        // An out-of-band submission advances only the device counter, like the DXR smoke probe
        // submitting through its own `CommandSync`.
        assert_eq!(counter.advance(), 1);
        assert_eq!(
            sync.queue_fence_value(),
            1,
            "the session view must see a submission its own context did not make"
        );

        // The local record still participates and the value never moves backwards.
        assert_eq!(sync.update_queue_fence(3), 3);
        assert_eq!(sync.queue_fence_value(), 3);
        assert_eq!(counter.advance(), 2);
        assert_eq!(sync.queue_fence_value(), 3);
        assert_eq!(counter.advance(), 3);
        assert_eq!(sync.queue_fence_value(), 3);
        assert_eq!(counter.advance(), 4);
        assert_eq!(sync.queue_fence_value(), 4);
    }

    #[test]
    fn ring_slot_rotates_three_ways() {
        assert_eq!(ring_slot(0), 0);
        assert_eq!(ring_slot(1), 1);
        assert_eq!(ring_slot(2), 2);
        assert_eq!(ring_slot(3), 0);
        assert_eq!(ring_slot(4), 1);
        assert_eq!(ring_slot(5), 2);
        // The invariant the oracle's P55 fix relies on: the slot reused by frame N is the one
        // frame N-3 used, and that submission has completed.
        assert_eq!(ring_slot(7), ring_slot(4));
        assert_eq!(ring_slot(9), ring_slot(6));
        assert!(ring_slot(u64::MAX) < RING_SLOTS);
    }

    #[test]
    fn required_fence_is_the_sentinel_while_any_list_is_open() {
        let sync = CommandSync::new();
        assert_eq!(
            sync.required_fence(),
            1,
            "no list: the next submit covers it"
        );
        sync.begin_list();
        assert_eq!(sync.required_fence(), FENCE_BLOCKED_BY_OPEN_LIST);
        sync.end_list();
        sync.update_queue_fence(41);
        assert_eq!(sync.required_fence(), 42);
    }

    #[test]
    fn retire_queue_blocks_while_a_list_is_open_and_only_flushes_at_the_fence() {
        let sync = CommandSync::new();
        let dropped = dropped_log();
        let mut queue: RetireQueue<Tracked> = RetireQueue::new();
        sync.begin_list();
        let required = queue.retire(Tracked::new("blocked", &dropped), &sync);
        assert_eq!(required, FENCE_BLOCKED_BY_OPEN_LIST);
        assert_eq!(queue.blocked_count(), 1);
        assert_eq!(queue.stats().blocked, 1);
        // Even with a huge completed value nothing is released while the list is open: the
        // submission fence of that list is unknown.
        let released = queue.flush(u64::MAX - 1, &sync);
        assert!(released.is_empty());
        drop(released);
        assert!(dropped.lock().expect("lock").is_empty());
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.stats().resolved_blocked, 0);
    }

    #[test]
    fn retire_queue_backfills_the_sentinel_only_when_the_last_list_closes() {
        let sync = CommandSync::new();
        let dropped = dropped_log();
        let mut queue: RetireQueue<Tracked> = RetireQueue::new();
        sync.begin_list();
        sync.begin_list();
        queue.retire(Tracked::new("a", &dropped), &sync);
        sync.end_list();
        queue.retire(Tracked::new("b", &dropped), &sync);
        // One list is still open: both entries stay blocked.
        assert!(queue.flush(u64::MAX - 1, &sync).is_empty());
        assert_eq!(queue.blocked_count(), 2);
        sync.end_list();
        // The last list closed; the back-fill uses the current queue-fence value.
        sync.update_queue_fence(5);
        let released = queue.flush(5, &sync);
        let names: Vec<&'static str> = released.iter().map(|tracked| tracked.name).collect();
        assert_eq!(names, vec!["a", "b"]);
        assert_eq!(queue.stats().resolved_blocked, 2);
        assert_eq!(queue.stats().released, 2);
        assert!(queue.is_empty());
        drop(released);
        assert_eq!(dropped.lock().expect("lock").len(), 2);
    }

    #[test]
    fn retire_queue_holds_an_entry_until_its_required_fence_completes() {
        let sync = CommandSync::new();
        let dropped = dropped_log();
        let mut queue: RetireQueue<Tracked> = RetireQueue::new();
        sync.update_queue_fence(10);
        // No open list: required = 11.
        assert_eq!(queue.retire(Tracked::new("late", &dropped), &sync), 11);
        assert!(queue.flush(10, &sync).is_empty(), "10 < 11");
        assert_eq!(queue.len(), 1);
        let released = queue.flush(11, &sync);
        assert_eq!(released.len(), 1);
        assert_eq!(queue.stats().released, 1);
        drop(released);
        assert_eq!(dropped.lock().expect("lock").as_slice(), ["late"]);
        assert!(queue.flush(99, &sync).is_empty());
    }

    #[test]
    fn retire_queue_drain_all_is_the_teardown_path() {
        let sync = CommandSync::new();
        let dropped = dropped_log();
        let mut queue: RetireQueue<Tracked> = RetireQueue::new();
        sync.begin_list();
        queue.retire(Tracked::new("x", &dropped), &sync);
        queue.retire(Tracked::new("y", &dropped), &sync);
        let drained = queue.drain_all();
        assert_eq!(drained.len(), 2);
        assert!(queue.is_empty());
        drop(drained);
        assert_eq!(dropped.lock().expect("lock").len(), 2);
    }

    #[test]
    fn fence_tickets_are_ordered_and_inclusive() {
        let early = FenceTicket::new(3);
        let late = FenceTicket::new(4);
        assert!(early < late);
        assert!(early.is_complete(3));
        assert!(early.is_complete(9));
        assert!(!late.is_complete(3));
        assert_eq!(late.to_string(), "fence#4");
    }

    #[test]
    fn subresource_indices_flatten_mips_and_layers() {
        // 2D array texture with 2 mips: layer 1 mip 0 is subresource 2.
        assert_eq!(subresource_index(0, 0, 2), 0);
        assert_eq!(subresource_index(1, 0, 2), 1);
        assert_eq!(subresource_index(0, 1, 2), 2);
        assert_eq!(subresource_index(1, 2, 2), 5);
    }

    #[test]
    fn upload_plan_single_copy_needs_256_pitch_and_512_offset() {
        use crate::footprint::{BufferToTextureRequest, DxgiFormat, UploadPlan};
        let rgba8 = DxgiFormat::try_from_dxgi(28).expect("RGBA8_UNORM");
        // 64 texels * 4 B = 256 B rows and a 512-aligned source: one legal copy.
        let legal = UploadPlan::plan(BufferToTextureRequest {
            format: rgba8,
            copy_width: 64,
            copy_height: 2,
            source_width: 64,
            source_height: 2,
            source_offset: 512,
            source_size: 4096,
            staging_offset: 0,
        })
        .expect("plan");
        assert!(legal.is_single_copy());
        assert_eq!(legal.footprint().row_pitch, 256);
        assert_eq!(legal.footprint().offset, 512);
        // 63 texels * 4 B = 252 B rows -> repack into a 256-pitch staging block.
        let compact = UploadPlan::plan(BufferToTextureRequest {
            format: rgba8,
            copy_width: 63,
            copy_height: 2,
            source_width: 63,
            source_height: 2,
            source_offset: 0,
            source_size: 4096,
            staging_offset: 0,
        })
        .expect("plan");
        assert!(!compact.is_single_copy());
        assert_eq!(compact.footprint().row_pitch, 256);
        // A 300 B source offset is not 512-aligned, so even a 256-pitch upload repacks.
        let unaligned = UploadPlan::plan(BufferToTextureRequest {
            format: rgba8,
            copy_width: 64,
            copy_height: 1,
            source_width: 64,
            source_height: 1,
            source_offset: 300,
            source_size: 4096,
            staging_offset: 0,
        })
        .expect("plan");
        assert!(!unaligned.is_single_copy());
    }

    #[test]
    fn readback_plan_flags_the_compact_per_row_residual() {
        use crate::footprint::{DxgiFormat, ReadbackPlan, TextureToBufferRequest};
        let rgba8 = DxgiFormat::try_from_dxgi(28).expect("RGBA8_UNORM");
        // 64 x 1 RGBA8: row_bytes 256, offset 0 -> one legal copy.
        let legal = ReadbackPlan::plan(TextureToBufferRequest {
            format: rgba8,
            width: 64,
            height: 1,
            buffer_offset: 0,
            buffer_size: 256,
        })
        .expect("plan");
        assert_eq!(legal.copy_count(), 1);
        assert!(legal.is_spec_legal());
        // 1 x 1 RGBA8: 4-byte rows, one copy per row, spec-invalid (the S5 residual).
        let compact = ReadbackPlan::plan(TextureToBufferRequest {
            format: rgba8,
            width: 1,
            height: 4,
            buffer_offset: 0,
            buffer_size: 16,
        })
        .expect("plan");
        assert_eq!(compact.copy_count(), 4);
        assert!(!compact.is_spec_legal());
        // Frame telemetry must be reproducible: the plan's row offsets are the compact pitch.
        for row in 0..4 {
            assert_eq!(
                compact.destination_offset(row).expect("row"),
                u64::from(row) * 4
            );
        }
    }

    #[test]
    fn pass_viewport_is_the_full_attachment_while_the_scissor_is_the_area() {
        // The GuiItemAtlas shape: a 512x512 atlas pass writing one 48x48 slot.
        let attachment = AttachmentSize::new(512, 512).expect("attachment");
        let area = ScissorRect::new(16, 32, 48, 48).expect("area");
        let pass = PassViewport::for_attachment(attachment, Some(area)).expect("pass viewport");
        assert_eq!(pass.viewport().width(), 512.0);
        assert_eq!(pass.viewport().height(), 512.0);
        assert_eq!(pass.scissor(), area);
        assert!(pass.covers_attachment(attachment));
        // No render area: the scissor is the whole attachment.
        let full = PassViewport::for_attachment(attachment, None).expect("full");
        assert_eq!(full.scissor(), ScissorRect::full(attachment));
        // An area outside the attachment is rejected, never silently clipped.
        assert!(
            PassViewport::for_attachment(
                attachment,
                Some(ScissorRect::new(500, 500, 48, 48).expect("area"))
            )
            .is_err()
        );
    }

    #[test]
    fn rect_conversion_rejects_values_outside_the_d3d12_range() {
        let fine = rect_of("test", ScissorRect::new(0, 0, 1920, 1080).expect("rect"))
            .expect("rect conversion");
        assert_eq!(fine.right, 1920);
        assert_eq!(fine.bottom, 1080);
        // The `ScissorRect` contract only bounds the u32 arithmetic; the RECT cast is separate.
        let huge = rect_of(
            "test",
            ScissorRect::new(i32::MAX as u32, 0, 1, 1).expect("rect"),
        );
        assert!(matches!(huge, Err(CommandError::ScissorTooLarge { .. })));
    }

    #[test]
    fn clear_hint_kind_is_checked_before_the_depth_clear() {
        // `ClearHint::Color` cannot clear a depth attachment; the type split is the guard.
        let hint = ClearHint::COLOR_ZERO;
        assert_eq!(hint.depth_value(), None);
        assert_eq!(ClearHint::REVERSED_Z_FAR.depth_value(), Some(0.0));
        assert_eq!(ClearHint::REVERSED_Z_FAR.stencil_value(), Some(0));
    }

    #[test]
    fn state_tracker_suppresses_same_state_and_staging_transitions() {
        // The exact machine `CommandContext::transition_*` drives, exercised without a device.
        let mut tracker = ResourceStateTracker::new();
        let texture = ResourceId::for_test(7);
        let request = |target| TransitionRequest {
            resource: texture,
            shape: ResourceShape::ColorTexture,
            heap: HeapKind::Default,
            initial_state: ResourceState::COMMON,
            target,
        };
        tracker.begin_list();
        // COMMON -> RENDER_TARGET emits one barrier with the tracked before state.
        match tracker.transition(request(ResourceUse::RenderTarget)) {
            Ok(TransitionOutcome::Barrier(barrier)) => {
                assert_eq!(barrier.before(), ResourceState::COMMON);
                assert_eq!(barrier.after(), ResourceState::RENDER_TARGET);
            }
            other => panic!("expected a barrier, got {other:?}"),
        }
        // The same transition again is suppressed: D3D12 rejects StateBefore == StateAfter.
        assert_eq!(
            tracker.transition(request(ResourceUse::RenderTarget)),
            Ok(TransitionOutcome::SuppressedSameState)
        );
        // RENDER_TARGET is not promotable, so the end-of-list restore is mandatory.
        let restore = tracker.finish_list();
        assert_eq!(restore.len(), 1);
        assert_eq!(restore[0].before(), ResourceState::RENDER_TARGET);
        assert_eq!(restore[0].after(), ResourceState::COMMON);
        assert_eq!(tracker.stats().end_of_list_restores, 1);
        // A UPLOAD-heap resource is never transitioned (the S3 guard in the tracker).
        tracker.begin_list();
        let upload = TransitionRequest {
            resource: ResourceId::for_test(8),
            shape: ResourceShape::Buffer,
            heap: HeapKind::Upload,
            initial_state: ResourceState::GENERIC_READ,
            target: ResourceUse::CopySource,
        };
        assert!(matches!(
            tracker.transition(upload),
            Ok(TransitionOutcome::SuppressedNonDefaultHeap { .. })
        ));
        assert_eq!(tracker.stats().suppressed_non_default_heap, 1);
        assert!(tracker.finish_list().is_empty());
    }

    #[test]
    fn the_tracker_rejects_a_transition_into_the_acceleration_structure_state() {
        // D3D12 has no way to transition *into* D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
        // (debug layer ERROR 526, and the list then fails Close with E_INVALIDARG). A future pass
        // that asks the tracker for it must get a typed error, not a doomed barrier.
        let mut tracker = ResourceStateTracker::new();
        let request = |target| TransitionRequest {
            resource: ResourceId::for_test(11),
            shape: ResourceShape::Buffer,
            heap: HeapKind::Default,
            initial_state: ResourceState::COMMON,
            target,
        };
        tracker.begin_list();
        assert_eq!(
            tracker.transition(request(ResourceUse::AccelerationStructure)),
            Err(TransitionError::AccelerationStructureTarget {
                from: ResourceState::COMMON,
            })
        );
        // The rejected plan left no tracked state behind.
        assert_eq!(tracker.len(), 0);

        // A buffer that *was created* in the AS state needs no transition into it: its initial
        // state is already AS, so the same-target request is suppressed rather than rejected.
        let mut tracker = ResourceStateTracker::new();
        tracker.begin_list();
        let already_as = TransitionRequest {
            resource: ResourceId::for_test(12),
            shape: ResourceShape::Buffer,
            heap: HeapKind::Default,
            initial_state: ResourceState::RAYTRACING_ACCELERATION_STRUCTURE,
            target: ResourceUse::AccelerationStructure,
        };
        assert_eq!(
            tracker.transition(already_as),
            Ok(TransitionOutcome::SuppressedSameState)
        );

        // Leaving the AS state is legal and is what a readback-after-build path would record.
        let to_common = TransitionRequest {
            target: ResourceUse::Common,
            ..already_as
        };
        match tracker.transition(to_common) {
            Ok(TransitionOutcome::Barrier(barrier)) => {
                assert_eq!(
                    barrier.before(),
                    ResourceState::RAYTRACING_ACCELERATION_STRUCTURE
                );
                assert_eq!(barrier.after(), ResourceState::COMMON);
            }
            other => panic!("expected an AS -> COMMON barrier, got {other:?}"),
        }
    }

    #[test]
    fn copy_range_and_alignment_errors_carry_the_offending_field() {
        assert!(check_range("copy", 0, 16, 16).is_ok());
        assert!(matches!(
            check_range("copy", 8, 16, 16),
            Err(CommandError::RangeOutOfBounds {
                start: 8,
                end: 24,
                size: 16,
                ..
            })
        ));
        assert!(matches!(
            check_range("copy", u64::MAX, 2, 16),
            Err(CommandError::RangeOutOfBounds { .. })
        ));
    }

    #[test]
    fn smoke_probe_resource_descriptions_are_valid_without_a_device() {
        // The probe's inputs must satisfy the creation contracts; checking them here turns a
        // usage-bit mistake into a CPU test failure instead of a lease-gated one.
        let format = GpuFormat::try_new(6).expect("RGBA8_UNORM");
        let usage = TextureUsage::from_raw(
            TextureUsage::RENDER_TARGET.raw() | TextureUsage::COPY_SRC | TextureUsage::COPY_DST,
        );
        let description = TextureDescription::texture_2d(format, 64, 1)
            .expect("64x1 texture")
            .with_usage(usage)
            .expect("render-target + copy usage");
        description.validate().expect("valid texture description");
        assert!(description.usage().render_attachment());
        assert!(description.clear_hint().is_some(), "optimized clear hint");
        assert_eq!(description.mip_levels(), 1);
        assert_eq!(description.depth_or_layers(), 1);
        // The staging/readback buffers are 256-byte byte buffers with stride 1.
        let staging = BufferDescription::for_buffer(1, 256).expect("staging description");
        assert_eq!(staging.height(), 1);
        assert_eq!(staging.allocation_width(), 256);
        // 64 x RGBA8 is exactly the 256-byte row the single-copy footprint requires.
        let rgba8 = DxgiFormat::try_from_dxgi(28).expect("RGBA8_UNORM");
        assert_eq!(
            crate::footprint::row_bytes_for(rgba8, 64).expect("row bytes"),
            256
        );
    }

    #[test]
    fn smoke_texture_clear_value_matches_its_creation_hint() {
        // The WARNING 820 regression: the probe's texture is created with the single creation
        // path's optimized clear value (COLOR_ZERO), so only that value keeps the fast path.
        let format = GpuFormat::try_new(6).expect("RGBA8_UNORM");
        let usage = TextureUsage::from_raw(
            TextureUsage::RENDER_TARGET.raw() | TextureUsage::COPY_SRC | TextureUsage::COPY_DST,
        );
        let description = TextureDescription::texture_2d(format, 64, 1)
            .expect("64x1 texture")
            .with_usage(usage)
            .expect("render-target + copy usage");
        let hint = optimized_color_clear(&description).expect("colour hint");
        assert_eq!(hint, [0.0, 0.0, 0.0, 0.0], "creation derives COLOR_ZERO");
        // The value the optimized clear issues is exactly the hint and therefore matches.
        assert_eq!(color_clear_matches_hint(&description, hint), Some(true));
        // The clear colour the probe used before the fix — red — is the mismatch the debug
        // layer reports as WARNING 820 (CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE).
        assert_eq!(
            color_clear_matches_hint(&description, [1.0, 0.0, 0.0, 1.0]),
            Some(false)
        );
        // Bit equality is deliberate: -0.0 against a +0.0 hint is treated as a mismatch (a
        // conservative false positive rather than a silent warning).
        assert_eq!(
            color_clear_matches_hint(&description, [-0.0, 0.0, 0.0, 0.0]),
            Some(false)
        );

        // A texture without a colour hint has no pairing rule at all.
        let plain = TextureDescription::texture_2d(format, 64, 1).expect("plain texture");
        assert_eq!(optimized_color_clear(&plain), None);
        assert_eq!(color_clear_matches_hint(&plain, [0.0; 4]), None);

        // A depth texture's hint is a depth value, not a colour one.
        let depth = GpuFormat::try_new(51).expect("D32_FLOAT");
        let depth_description = TextureDescription::texture_2d(depth, 64, 64)
            .expect("depth texture")
            .with_usage(TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT))
            .expect("depth attachment usage");
        assert!(depth_description.clear_hint().is_some());
        assert_eq!(optimized_color_clear(&depth_description), None);
    }

    fn render_target_description(ordinal: u32) -> TextureDescription {
        let format = GpuFormat::try_new(ordinal).expect("format ordinal");
        TextureDescription::texture_2d(format, 64, 64)
            .expect("texture")
            .with_usage(TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT))
            .expect("render attachment usage")
    }

    #[test]
    fn render_pass_color_desc_carries_the_requested_clear_value() {
        // The WARNING 820 fix: the unpaired world clear (fog/sky) is expressed as an arbitrary
        // render-pass clear value, not as a `ClearRenderTargetView` against a creation hint.
        let description = render_target_description(6); // RGBA8_UNORM
        let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0x1234 };
        let clear = [0.25, 0.5, 0.75, 1.0];
        let desc = render_pass_color_desc(handle, Some(clear), &description).expect("clear desc");
        assert_eq!(desc.cpuDescriptor.ptr, handle.ptr);
        assert_eq!(
            desc.BeginningAccess.Type,
            D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR
        );
        assert_eq!(
            desc.EndingAccess.Type,
            D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE
        );
        // SAFETY: the beginning access is a CLEAR variant, so the union holds ClearParameters.
        let value = unsafe { desc.BeginningAccess.Anonymous.Clear.ClearValue };
        assert_eq!(
            value.Format,
            windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM
        );
        // SAFETY: a colour-format CLEAR value initialises the Colour union variant.
        let actual = unsafe { value.Anonymous.Color };
        assert_eq!(
            actual.map(f32::to_bits),
            clear.map(f32::to_bits),
            "the render-pass clear must carry the requested value bit-exactly"
        );
        assert_eq!(
            color_clear_matches_hint(&description, clear),
            Some(false),
            "this is exactly the value that would raise WARNING 820 through ClearRenderTargetView"
        );

        // LOAD stays LOAD: no clear, PRESERVE.
        let load = render_pass_color_desc(handle, None, &description).expect("load desc");
        assert_eq!(
            load.BeginningAccess.Type,
            D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_PRESERVE
        );
    }

    #[test]
    fn render_pass_depth_desc_clears_only_the_planes_that_exist() {
        let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0x5678 };
        // D32_FLOAT: no stencil plane, so the stencil access is NO_ACCESS, not CLEAR.
        let d32 = render_target_description(51);
        let clear = render_pass_depth_desc(handle, &d32, Some(ClearHint::REVERSED_Z_FAR))
            .expect("depth clear desc");
        assert_eq!(
            clear.DepthBeginningAccess.Type,
            D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR
        );
        assert_eq!(
            clear.StencilBeginningAccess.Type,
            D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_NO_ACCESS
        );
        assert_eq!(
            clear.DepthEndingAccess.Type,
            D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE
        );
        assert_eq!(
            clear.StencilEndingAccess.Type,
            D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_NO_ACCESS
        );
        // SAFETY: the depth beginning access is a CLEAR variant.
        let value = unsafe {
            clear
                .DepthBeginningAccess
                .Anonymous
                .Clear
                .ClearValue
                .Anonymous
                .DepthStencil
        };
        assert_eq!(value.Depth, 0.0, "reverse-Z far plane");
        assert_eq!(value.Stencil, 0);

        // D24_UNORM_S8_UINT: the stencil plane exists and the requested value is carried.
        let d24 = render_target_description(53);
        let explicit = ClearHint::Depth {
            depth: 1.0,
            stencil: 7,
        };
        let stencil_clear =
            render_pass_depth_desc(handle, &d24, Some(explicit)).expect("depth/stencil clear");
        assert_eq!(
            stencil_clear.StencilBeginningAccess.Type,
            D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR
        );
        assert_eq!(
            stencil_clear.StencilEndingAccess.Type,
            D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE
        );
        // SAFETY: the stencil beginning access is a CLEAR variant.
        let value = unsafe {
            stencil_clear
                .StencilBeginningAccess
                .Anonymous
                .Clear
                .ClearValue
                .Anonymous
                .DepthStencil
        };
        assert_eq!(value.Depth, 1.0);
        assert_eq!(value.Stencil, 7);

        // LOAD (the reverse-Z pre-clear contract) preserves both planes.
        let load = render_pass_depth_desc(handle, &d24, None).expect("depth load desc");
        assert_eq!(
            load.DepthBeginningAccess.Type,
            D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_PRESERVE
        );
        assert_eq!(
            load.StencilBeginningAccess.Type,
            D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_PRESERVE
        );
    }

    #[test]
    fn validation_messages_are_classified_from_the_debug_layer_text() {
        // The exact WARNING 820 text the leased smoke run reported.
        let warning = "ID3D12CommandList::ClearRenderTargetView: The clear values do not match \
                       those passed to resource creation. [ EXECUTION WARNING #820: \
                       CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE]";
        let (severity, id) = classify_validation_message(warning);
        assert_eq!(severity, ValidationSeverity::Warning);
        assert_eq!(id, Some(820));
        assert!(severity.is_failure());

        // The prefix form some runtimes use is understood as well.
        let prefixed = "D3D12 WARNING: ID3D12CommandList::DrawInstanced: state mismatch \
                        [ EXECUTION WARNING #999: INVALIDDRAW]";
        assert_eq!(
            classify_validation_message(prefixed),
            (ValidationSeverity::Warning, Some(999))
        );

        // Creation-time errors and corruption are failures with their own label.
        let error = "CreateCommittedResource: invalid desc [ STATE_CREATION ERROR #123: \
                     CREATERESOURCE]";
        assert_eq!(
            classify_validation_message(error),
            (ValidationSeverity::Error, Some(123))
        );
        let corruption = "GPU is gone [ EXECUTION CORRUPTION #7: DEVICEREMOVED]";
        assert_eq!(
            classify_validation_message(corruption).0,
            ValidationSeverity::Corruption
        );

        // A message with no tag is counted as unknown and never fails a clean session.
        assert_eq!(
            classify_validation_message("just some text"),
            (ValidationSeverity::Unknown, None)
        );
        let info = "resource barrier hint [ EXECUTION INFO #4: BARRIERHINT]";
        assert_eq!(
            classify_validation_message(info).0,
            ValidationSeverity::Info
        );

        let mut counts = ValidationCounts::default();
        assert!(counts.is_clean());
        counts.record(ValidationSeverity::Info);
        counts.record(ValidationSeverity::Unknown);
        assert!(counts.is_clean(), "info/unknown never fail a session");
        counts.record(ValidationSeverity::Warning);
        assert!(!counts.is_clean(), "one WARNING 820 is a failure");
        assert_eq!(
            counts.summary(),
            "corruption=0 error=0 warning=1 info=1 message=0 unknown=1"
        );

        // Every message the probe recorded keep their id for the evidence line.
        let message = ValidationMessage {
            severity,
            id,
            description: warning.to_owned(),
        };
        assert!(
            message
                .summary()
                .starts_with("WARNING#820 ID3D12CommandList")
        );
    }

    #[test]
    fn validation_sink_lines_carry_the_severity_the_infoqueue_drops() {
        // Captured verbatim from `dll-diag-validation.log` of the leased probe runs: the sink is
        // the only channel that records severity and id, because the InfoQueue description for
        // 820 has neither ("…The clear values do not match those passed to resource creation…").
        let text = "\
[t=     47.4ms] [val-session] begin pid=7116 layer=1 gpu_validation=0 info=0 sink=C:\\ws\\dll-diag-validation.log\n\
[t=     56.5ms] [val] first sev=WARNING id=820 count=1 desc=ID3D12CommandList::ClearRenderTargetView: \
The clear values do not match those passed to resource creation. The clear operation is typically \
slower as a result; but will still clear to the desired value.\n\
[t=     56.5ms] [val-totals] new-unique total=1 unique=1 corruption=0 error=0 warning=1 info=0 \
overflow_unique=0\n\
[t=     58.2ms] [val-inventory] final unique=1 total=1\n\
[t=     58.2ms] [val] sev=WARNING id=820 count=1 desc=ID3D12CommandList::ClearRenderTargetView: \
The clear values do not match those passed to resource creation. The clear operation is typically \
slower as a result; but will still clear to the desired value.\n\
[t=     78.6ms] [val] first sev=ERROR id=921 count=1 desc=ID3D12Resource3::<final-release>: \
CORRUPTION: An ID3D12Resource object is referenced by GPU operations in-flight.\n";
        let mut messages = Vec::new();
        let added = absorb_sink_text(text, &mut messages);
        assert_eq!(added, 2, "session/totals/inventory lines are not messages");
        assert_eq!(messages[0].severity, ValidationSeverity::Warning);
        assert_eq!(messages[0].id, Some(820));
        assert!(
            messages[0]
                .description
                .starts_with("ID3D12CommandList::ClearRenderTargetView")
        );
        assert!(messages[0].severity.is_failure());
        assert_eq!(messages[1].severity, ValidationSeverity::Error);
        assert_eq!(messages[1].id, Some(921));

        let mut counts = ValidationCounts::default();
        for message in &messages {
            counts.record(message.severity);
        }
        assert!(!counts.is_clean());
        assert_eq!(
            counts.summary(),
            "corruption=0 error=1 warning=1 info=0 message=0 unknown=0"
        );

        // The final-inventory replay of the same message must not double count.
        assert_eq!(absorb_sink_text(text, &mut messages), 0);
        assert_eq!(messages.len(), 2);

        // A clean session window parses to nothing.
        let clean = "\
[t=     54.4ms] [val-session] begin pid=16376 layer=1 gpu_validation=0 info=0 sink=C:\\ws\\log\n\
[t=     63.0ms] [val-inventory] final unique=0 total=0\n\
[t=     63.0ms] [val-totals] final total=0 unique=0 corruption=0 error=0 warning=0 info=0 \
overflow_unique=0\n\
[t=     63.0ms] [val-session] end pid=16376 total=0 unique=0\n";
        let mut clean_messages = Vec::new();
        assert_eq!(absorb_sink_text(clean, &mut clean_messages), 0);
        assert!(clean_messages.is_empty());
    }

    #[test]
    fn validation_tail_reads_only_the_probe_window() {
        // A fake sink file: an old session, our session's begin line, then nothing yet.
        // `renderer/target/` is build output (gitignored) and always writable for a test run;
        // the system temp directory is not guaranteed to be (sandboxes, service profiles).
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/cmd-tail-tests")
            .join(format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.subsec_nanos())
                    .unwrap_or(0)
            ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("dll-diag-validation.log");
        let old_session = "[t=      1.0ms] [val-session] begin pid=999 layer=1 gpu_validation=0 \
                           info=0 sink=x\n\
                           [t=      2.0ms] [val] first sev=ERROR id=1 count=1 desc=old session \
                           error\n";
        std::fs::write(
            &path,
            format!(
                "=== validation log ===\n{old_session}[t=      3.0ms] [val-session] begin \
                 pid=4242 layer=1 gpu_validation=0 info=0 sink=x\n"
            ),
        )
        .expect("write log");

        // The wrong pid has no session line.
        assert!(ValidationTail::open_at(&path, 7).is_none());
        let mut tail = ValidationTail::open_at(&path, 4242).expect("session found");
        assert!(
            tail.drain().is_empty(),
            "nothing appended since the window opened"
        );
        assert!(tail.messages().is_empty());

        // The window only sees lines appended after `open_at`: the old session's ERROR is out.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append");
        use std::io::Write;
        file.write_all(
            b"[t=      4.0ms] [val] first sev=WARNING id=820 count=1 desc=clear mismatch\n",
        )
        .expect("append warning");
        file.flush().expect("flush");
        let drained = tail.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].severity, ValidationSeverity::Warning);
        assert_eq!(drained[0].id, Some(820));
        assert_eq!(tail.counts().warning, 1);

        // A partial trailing line is not consumed until its newline arrives.
        file.write_all(b"[t=      5.0ms] [val] first sev=ERROR id=921 count=1 desc=in-flight")
            .expect("partial");
        file.flush().expect("flush");
        assert!(tail.drain().is_empty(), "partial line must wait");
        assert_eq!(tail.counts().error, 0);
        file.write_all(b"\n").expect("newline");
        file.flush().expect("flush");
        assert_eq!(tail.drain().len(), 1);
        assert_eq!(tail.counts().error, 1);

        // Repeats and totals lines do not change the distinct-message counts.
        file.write_all(
            b"[t=      6.0ms] [val-count] sev=WARNING id=820 count=2 desc=clear mismatch\n\
              [t=      6.0ms] [val-totals] final total=2 unique=2 corruption=0 error=1 warning=1 \
              info=0 overflow_unique=0\n",
        )
        .expect("repeat");
        file.flush().expect("flush");
        assert!(
            tail.drain().is_empty(),
            "repeat and totals add no new message"
        );
        assert_eq!(tail.counts().warning, 1);
        assert_eq!(tail.counts().error, 1);
        assert!(!tail.counts().is_clean());

        // The surfaced counts are distinct messages; the InfoQueue sample count is evidence only.
        tail.note_infoqueue(3);
        assert_eq!(tail.infoqueue_samples(), 3);
        assert_eq!(tail.messages().len(), 2);
        assert_eq!(tail.path(), path.as_path());

        drop(file);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn indirect_argument_ranges_require_alignment_and_capacity() {
        // One 20-byte indexed record fits exactly.
        assert!(check_indirect_range("drawIndexedIndirect", "offset", 20, 0, 1, 20).is_ok());
        // Two records need 40 bytes; 39 is one short.
        assert!(matches!(
            check_indirect_range("drawIndexedIndirect", "offset", 20, 0, 2, 39),
            Err(CommandError::RangeOutOfBounds {
                start: 0,
                end: 40,
                size: 39,
                ..
            })
        ));
        // A zero-count call still has to point at (or past) the end of the buffer.
        assert!(check_indirect_range("drawIndirect", "offset", 16, 16, 0, 16).is_ok());
        // D3D12 requires a 4-byte aligned argument offset.
        assert!(matches!(
            check_indirect_range("drawIndirect", "offset", 16, 2, 1, 64),
            Err(CommandError::UnalignedIndirect {
                field: "offset",
                value: 2,
                alignment: 4,
                ..
            })
        ));
        // The offset + range addition must not wrap.
        assert!(matches!(
            check_indirect_range(
                "drawIndexedIndirect",
                "offset",
                20,
                u64::MAX - 3,
                1,
                u64::MAX
            ),
            Err(CommandError::RangeOutOfBounds { end: u64::MAX, .. })
        ));
        // A 4-byte count slot at an unaligned count offset is rejected the same way.
        assert!(matches!(
            check_indirect_range("drawIndexedIndirectCount", "countOffset", 4, 6, 1, 16),
            Err(CommandError::UnalignedIndirect { .. })
        ));
        // A count slot that does not fit the count buffer is a range error.
        assert!(matches!(
            check_indirect_range("drawIndexedIndirectCount", "countOffset", 4, 12, 1, 12),
            Err(CommandError::RangeOutOfBounds { .. })
        ));
    }

    /// The ABI v2 indexed batch's CPU contract: a terrain-shaped 1188-record batch passes, and
    /// every short/mismatched array is a typed error before any native recording. The per-draw
    /// ChunkSection CBV address list is required exactly when the root index is set.
    #[test]
    fn the_draw_indexed_batch_contract_accepts_terrain_and_rejects_short_arrays() {
        let count = 1188usize;
        let index_counts = vec![6u32; count];
        let first_indices: Vec<u32> = (0..count as u32).map(|i| i * 2).collect();
        let base_vertices: Vec<i32> = (0..count as i32).map(|i| -i).collect();
        let addresses: Vec<u64> = (0..count).map(|i| 0x1000 + (i as u64) * 256).collect();
        assert!(
            validate_draw_indexed_batch(
                Some(2),
                &addresses,
                &index_counts,
                &first_indices,
                &base_vertices
            )
            .is_ok()
        );
        // No per-draw CBV is also valid (the interleaved multiDrawIndexed shape).
        assert!(
            validate_draw_indexed_batch(None, &[], &index_counts, &first_indices, &base_vertices)
                .is_ok()
        );
        // An empty batch is a no-op, not an error.
        assert!(validate_draw_indexed_batch(Some(0), &[], &[], &[], &[]).is_ok());
        // Short arrays are rejected, never a panic.
        assert!(matches!(
            validate_draw_indexed_batch(
                Some(2),
                &addresses,
                &index_counts,
                &first_indices[..count - 1],
                &base_vertices
            ),
            Err(CommandError::BindingCountMismatch { .. })
        ));
        assert!(matches!(
            validate_draw_indexed_batch(
                Some(2),
                &addresses[..count - 1],
                &index_counts,
                &first_indices,
                &base_vertices
            ),
            Err(CommandError::BindingCountMismatch { .. })
        ));
    }

    /// End-to-end proof: create resources, record two lists on two ring slots, submit, wait,
    /// read one byte back. Needs a D3D12 device and submits GPU work, so it only runs under
    /// the factory GPU lease:
    ///
    /// ```powershell
    /// python factory/cli.py lease acquire --kind gpu --owner w2-command --ttl 600 --json
    /// $env:DX12_WORKSPACE = (Get-Location).Path
    /// cargo test -p redstone-gpu -- --ignored command_smoke
    /// python factory/cli.py lease release --kind gpu --id <leaseId>
    /// ```
    #[test]
    #[ignore = "creates a D3D12 device and submits GPU work; run under the factory GPU lease"]
    fn command_smoke_probe_requires_a_lease() {
        let device = crate::device::device_smoke_test().expect("device");
        let report = command_smoke(&device).expect("command smoke");
        assert_eq!(report.uploaded_byte, SMOKE_FILL);
        assert_eq!(report.cleared_byte, SMOKE_CLEAR_BYTE);
        assert_ne!(
            report.uploaded_byte, report.cleared_byte,
            "the optimized clear must overwrite the uploaded row"
        );
        assert!(report.fence_value > 0);
        assert_eq!(report.stats.submits, 2, "two lists were submitted");
        assert_eq!(report.stats.lists_begun, 2);
        assert!(report.stats.transition_barriers > 0);
        assert!(report.stats.clears >= 1);
        assert_eq!(
            report.stats.copies, 3,
            "one upload copy plus two readback copies"
        );
        // The probe fails itself on a dirty session; assert the report agrees so a future
        // refactor cannot drop the WARNING 820 check.
        if report.validation_on {
            assert!(
                report.validation_sink,
                "the validation sink must be observable when the debug layer is on"
            );
            assert!(
                report.validation.is_clean(),
                "validation session: {}",
                report.validation.summary()
            );
            assert!(
                report
                    .validation_messages
                    .iter()
                    .all(|message| !message.severity.is_failure())
            );
        }
        println!("{}", report.line);
    }
}
