//! The P33 main command-list executor.
//!
//! The frozen oracle's `MainCommandExecutor` (`native/src/dx12_async_executor.{h,cpp}`) owns a
//! four-slot `(allocator, DIRECT list)` ring plus its own fence. It is the *parent* list of the
//! parallel-bundle path:
//!
//! 1. [`AsyncExecutor::try_begin_frame`] starts a frame non-blockingly. The target slot's previous
//!    submission must have completed; otherwise the call returns `false` and the caller skips the
//!    frame instead of waiting on the GPU (the oracle never blocks the main thread here).
//! 2. [`AsyncExecutor::add_transition`] queues a resource barrier. Bundles may not contain
//!    barriers, so every transition for the frame is encoded on this list first.
//! 3. [`AsyncExecutor::add_bundle`] queues a recorded bundle in insertion order.
//! 4. [`AsyncExecutor::end_frame`] encodes the barriers, replays the bundles in order, closes the
//!    list, executes it and signals the executor fence, returning the submit fence value.
//!
//! Ordering matters: barriers must run before the bundles, and bundles must replay in the order
//! the pass recorded them (overlapping/blended geometry is order-dependent).
//!
//! The executor is independent of [`CommandContext`](crate::cmd::CommandContext): the synchronous
//! encoder keeps its own ring, and the executor's fence values are its own. That is the oracle's
//! shape; the ABI exposes the fence value so the caller can wait for the frame.

#![allow(unsafe_code)] // D3D12 command-list execution and barriers.

use std::mem::ManuallyDrop;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12DescriptorHeap, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
};
use windows::core::Interface;

use crate::device::{Device, Queue};
use crate::error::GpuError;
use crate::fence::Fence;

/// Frame slots the executor rotates through (`kFramesInFlight`).
pub const EXECUTOR_FRAMES_IN_FLIGHT: u32 = 4;

/// A rejected executor operation.
#[derive(Debug, thiserror::Error)]
pub enum ExecutorError {
    /// Command allocator/list/fence creation failed.
    #[error("create the executor: {source}")]
    Create {
        /// Underlying device error.
        #[source]
        source: GpuError,
    },

    /// A command-list/fence operation failed.
    #[error("{context} failed: {source}")]
    Command {
        /// Call site.
        context: &'static str,
        /// Underlying device error.
        #[source]
        source: GpuError,
    },

    /// No frame is open.
    #[error("the executor has no frame in progress")]
    NoFrame,

    /// A transition has identical before/after states (D3D12 rejects it).
    #[error(
        "transition state is unchanged ({state}); D3D12 rejects a same-state transition barrier"
    )]
    SameState {
        /// The identical state.
        state: u32,
    },
}

/// One fence-keyed executor slot.
struct ExecutorSlot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    submitted: u64,
}

/// Counters (the oracle's `MainCommandExecutor::Stats`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecutorStats {
    /// Frames submitted.
    pub frames_submitted: u64,
    /// Bundles replayed.
    pub bundles_executed: u64,
    /// Barriers encoded.
    pub barriers_executed: u64,
}

/// A queued transition. The resource is kept alive by the `AddRef` the clone holds until the
/// barrier is encoded.
struct PendingTransition {
    resource: ID3D12Resource,
    before: u32,
    after: u32,
}

/// The P33 main command-list executor.
pub struct AsyncExecutor {
    queue: Queue,
    fence: Fence,
    heap: ID3D12DescriptorHeap,
    slots: Vec<ExecutorSlot>,
    slot_index: usize,
    last_fence: u64,
    frame_in_progress: bool,
    bundles: Vec<ID3D12GraphicsCommandList>,
    transitions: Vec<PendingTransition>,
    stats: ExecutorStats,
}

// SAFETY: the executor is used through `&mut` under the owner's lock; the D3D12 queue, fence and
// command lists are free-threaded interfaces. The only `&self` methods that can run concurrently
// with another thread are the plain counter/fence reads, which do not mutate D3D12 state.
unsafe impl Send for AsyncExecutor {}

impl AsyncExecutor {
    /// Create the four-slot ring and the executor fence; bind `heap` at every frame begin.
    pub fn create(device: &Device, heap: &ID3D12DescriptorHeap) -> Result<Self, ExecutorError> {
        let raw_device = device.raw_device();
        let fence = device
            .create_fence(0)
            .map_err(|source| ExecutorError::Create { source })?;
        let mut slots = Vec::with_capacity(EXECUTOR_FRAMES_IN_FLIGHT as usize);
        for _ in 0..EXECUTOR_FRAMES_IN_FLIGHT {
            // SAFETY: plain device calls with default node mask; errors are mapped below.
            let allocator = unsafe {
                raw_device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .map_err(|error| ExecutorError::Create {
                        source: GpuError::hresult("CreateCommandAllocator (executor)", &error),
                    })?
            };
            // SAFETY: the allocator is live; `None` initial PSO is valid.
            let list: ID3D12GraphicsCommandList = unsafe {
                raw_device
                    .CreateCommandList(
                        0,
                        D3D12_COMMAND_LIST_TYPE_DIRECT,
                        &allocator,
                        None::<&ID3D12PipelineState>,
                    )
                    .map_err(|error| ExecutorError::Create {
                        source: GpuError::hresult("CreateCommandList (executor)", &error),
                    })?
            };
            // SAFETY: the list is live and was just created.
            unsafe { list.Close() }.map_err(|error| ExecutorError::Create {
                source: GpuError::hresult("Close (executor initial state)", &error),
            })?;
            slots.push(ExecutorSlot {
                allocator,
                list,
                submitted: 0,
            });
        }
        Ok(Self {
            queue: Queue::from_raw(
                device.queue().raw().clone(),
                device.queue().timestamp_frequency(),
            ),
            fence,
            heap: heap.clone(),
            slots,
            slot_index: 0,
            last_fence: 0,
            frame_in_progress: false,
            bundles: Vec::new(),
            transitions: Vec::new(),
            stats: ExecutorStats::default(),
        })
    }

    /// The fence's completed value.
    pub fn completed(&self) -> u64 {
        self.fence.get_completed()
    }

    /// Whether a frame is recording.
    pub const fn is_frame_in_progress(&self) -> bool {
        self.frame_in_progress
    }

    /// The fence value of the last submitted frame (0 before the first).
    pub const fn last_fence_value(&self) -> u64 {
        self.last_fence
    }

    /// Counters.
    pub const fn stats(&self) -> ExecutorStats {
        self.stats
    }

    /// Begin a frame if the target slot's previous submission completed; never waits.
    pub fn try_begin_frame(&mut self) -> Result<bool, ExecutorError> {
        if self.frame_in_progress {
            return Ok(false);
        }
        let slot = &self.slots[self.slot_index];
        if slot.submitted > 0 && self.fence.get_completed() < slot.submitted {
            // The oracle returns false and lets the caller skip the frame; waiting here would
            // put a GPU stall on the main thread.
            return Ok(false);
        }
        // SAFETY: the slot's previous submission completed (checked above), so resetting its
        // allocator cannot discard in-flight commands.
        unsafe { slot.allocator.Reset() }.map_err(|error| ExecutorError::Command {
            context: "ID3D12CommandAllocator::Reset (executor)",
            source: GpuError::hresult("ID3D12CommandAllocator::Reset", &error),
        })?;
        // SAFETY: the allocator is live and not referenced by another list.
        unsafe {
            slot.list
                .Reset(&slot.allocator, None::<&ID3D12PipelineState>)
        }
        .map_err(|error| ExecutorError::Command {
            context: "ID3D12GraphicsCommandList::Reset (executor)",
            source: GpuError::hresult("ID3D12GraphicsCommandList::Reset", &error),
        })?;
        // The parent list binds the shared shader-visible draw heap: the bundles recorded with
        // the same heap resolve their descriptor-table handles against this binding.
        // SAFETY: the heap is live for the executor lifetime; one call per list is legal.
        unsafe { slot.list.SetDescriptorHeaps(&[Some(self.heap.clone())]) };
        self.bundles.clear();
        self.transitions.clear();
        self.frame_in_progress = true;
        Ok(true)
    }

    /// Queue a recorded bundle for ordered replay.
    pub fn add_bundle(&mut self, bundle: &ID3D12GraphicsCommandList) -> Result<(), ExecutorError> {
        if !self.frame_in_progress {
            return Err(ExecutorError::NoFrame);
        }
        self.bundles.push(bundle.clone());
        Ok(())
    }

    /// Queue a resource transition (encoded before every bundle in [`Self::end_frame`]).
    pub fn add_transition(
        &mut self,
        resource: &ID3D12Resource,
        before: u32,
        after: u32,
    ) -> Result<(), ExecutorError> {
        if !self.frame_in_progress {
            return Err(ExecutorError::NoFrame);
        }
        if before == after {
            return Err(ExecutorError::SameState { state: before });
        }
        self.transitions.push(PendingTransition {
            resource: resource.clone(),
            before,
            after,
        });
        Ok(())
    }

    /// Encode transitions, replay bundles in order, close, execute and signal.
    ///
    /// Returns the submit fence value; every failure clears the frame so the next
    /// `try_begin_frame` can engage.
    pub fn end_frame(&mut self) -> Result<u64, ExecutorError> {
        if !self.frame_in_progress {
            return Err(ExecutorError::NoFrame);
        }
        let result = self.end_frame_inner();
        self.frame_in_progress = false;
        self.bundles.clear();
        self.transitions.clear();
        result
    }

    fn end_frame_inner(&mut self) -> Result<u64, ExecutorError> {
        let slot = &mut self.slots[self.slot_index];
        // 1) Barriers first: a bundle may not contain a barrier, so the parent list owns them.
        if !self.transitions.is_empty() {
            let count = self.transitions.len();
            let mut barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(count);
            for transition in &self.transitions {
                let body = D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(transition.resource.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATES(transition.before as i32),
                    StateAfter: D3D12_RESOURCE_STATES(transition.after as i32),
                };
                barriers.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Transition: ManuallyDrop::new(body),
                    },
                });
            }
            // SAFETY: every barrier owns its resource reference for the call (dropped explicitly
            // below); the list is open.
            unsafe { slot.list.ResourceBarrier(&barriers) };
            // Each `ManuallyDrop` owns one AddRef; release it now that the runtime copied the
            // barriers. The outer struct has no Drop implementation.
            for barrier in &mut barriers {
                // SAFETY: this vec only holds transition barriers constructed just above.
                unsafe {
                    let transition =
                        ManuallyDrop::into_inner(std::ptr::read(&barrier.Anonymous.Transition));
                    drop(ManuallyDrop::into_inner(transition.pResource));
                }
            }
            self.stats.barriers_executed += count as u64;
        }
        // 2) Replay bundles in insertion order (order affects overlap/blend output).
        let bundle_count = self.bundles.len();
        for bundle in &self.bundles {
            // SAFETY: the parent list is open and the bundle was closed by `BundleRecorder::end`.
            unsafe { slot.list.ExecuteBundle(bundle) };
        }
        self.stats.bundles_executed += bundle_count as u64;
        // 3) Close, execute and signal the executor's own fence.
        // SAFETY: the list is open and owns no other references.
        unsafe { slot.list.Close() }.map_err(|error| ExecutorError::Command {
            context: "ID3D12GraphicsCommandList::Close (executor)",
            source: GpuError::hresult("ID3D12GraphicsCommandList::Close", &error),
        })?;
        let list: ID3D12CommandList = slot.list.cast().map_err(|error| ExecutorError::Command {
            context: "cast executor command list",
            source: GpuError::hresult("cast executor command list", &error),
        })?;
        let lists = [Some(list)];
        // SAFETY: the list is closed; `ExecuteCommandLists` only enqueues, and both interfaces
        // are live.
        unsafe { self.queue.raw().ExecuteCommandLists(&lists) };
        let value =
            self.fence
                .signal_next(&self.queue)
                .map_err(|source| ExecutorError::Command {
                    context: "Signal (executor)",
                    source,
                })?;
        slot.submitted = value;
        self.last_fence = value;
        self.slot_index = (self.slot_index + 1) % EXECUTOR_FRAMES_IN_FLIGHT as usize;
        self.stats.frames_submitted += 1;
        Ok(value)
    }

    /// Block until `value` completes; `timeout_ms == 0` means infinite. `value == 0` is complete.
    pub fn wait_frame(&self, value: u64, timeout_ms: u64) -> bool {
        if value == 0 {
            return true;
        }
        let timeout = if timeout_ms == 0 {
            None
        } else {
            Some(Duration::from_millis(timeout_ms))
        };
        self.fence.wait(value, timeout).is_ok()
    }

    /// Wait for the last submitted frame (bounded by `timeout`); used by destroy.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        self.fence.wait(self.last_fence, Some(timeout)).is_ok()
    }
}
