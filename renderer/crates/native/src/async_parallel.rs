//! P33 parallel bundle recording: descriptor partition, fence manager, bundle pool, executor.
//!
//! This module is the bridge half of the frozen oracle's `dx12_async_*` subsystem
//! (`native/src/dx12_async_{descriptor,fence,bundle,executor}.{h,cpp}` plus
//! `native/src/jni_bridge_p33.cpp`). The typed D3D12 objects live in `redstone-gpu`:
//!
//! | ABI family | `redstone-gpu` type | Oracle |
//! |---|---|---|
//! | `dx12AsyncDescriptor*` | [`PartitionedDescriptorAllocator`] | `PartitionedDescriptorAllocator` |
//! | `dx12AsyncFence*` | [`AsyncFenceManager`] | `AsyncFenceManager` |
//! | `dx12AsyncBundle*` | [`BundlePool`]/[`BundleRecorder`] | `BundleRecorderPool`/`BundleRecorder` |
//! | `dx12AsyncExecutor*` | [`AsyncExecutor`] | `MainCommandExecutor` |
//!
//! This layer owns the handle tables, the resolution from Java `jlong` handles to live objects,
//! and the bridge-lock protocol:
//!
//! * every handle is generation-checked by [`crate::state::HandleTable`]; a stale handle is a
//!   typed error, never a pointer reuse;
//! * blocking calls (`dx12AsyncFenceWait`, `dx12AsyncExecutorWaitFrame`) and the monitor-thread
//!   callback path **never run while the bridge mutex is held**; the free functions clone the
//!   `Arc` under the lock and drop it before waiting/calling back, which keeps the lock order
//!   bridge -> object (never the reverse) and keeps a Java callback from deadlocking on a bridge
//!   export;
//! * a recorded bundle is returned as a generation-checked handle instead of the oracle's raw
//!   `ID3D12GraphicsCommandList*`. The `COM` reference is owned by the registry, so
//!   `dx12ExecuteBundle`/`dx12AsyncExecutorAddBundle` resolve a live list or fail typed
//!   (`JNI-BRIDGE.md` §20 documents this deviation).
//!
//! Java has no live call site for the bundle recording/executor half in this tree
//! (`Dx12AsyncContext` creates the descriptor allocator and the bundle pool; the 26.4
//! `RenderPass.Draw` contract removed the per-draw vertex/index arrays the recorder used), so the
//! exports are exercised by the offscreen tests: `renderer/crates/gpu/tests/parallel_bundle_gpu.rs`
//! and `state::tests::the_p33_bundle_executor_is_validation_clean`.

#![allow(unsafe_code)] // COM/resource resolution for the executor's barriers.

use std::sync::{Arc, Mutex};

use redstone_diag::{Level, diag, evidence};
use redstone_gpu::{
    AsyncExecutor, AsyncFenceManager, BundlePool, ExecutorError, FenceCallback, PartitionError,
    PartitionedDescriptorAllocator,
};
use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};

use crate::state::{
    self, Bridge, BridgeError, HandleTable, Object, require_encoder, require_encoder_mut,
};

/// A recorded bundle returned by `dx12AsyncBundleEnd`.
struct RecordedBundle {
    list: ID3D12GraphicsCommandList,
    /// Pool/worker the bundle was recorded from (evidence + ownership diagnostics).
    pool: u64,
    worker: u32,
}

/// The P33 registries, one field per ABI family.
#[derive(Default)]
pub(crate) struct ParallelState {
    descriptors: HandleTable<Arc<PartitionedDescriptorAllocator>>,
    pools: HandleTable<Arc<BundlePool>>,
    fences: HandleTable<Arc<AsyncFenceManager>>,
    executors: HandleTable<Arc<Mutex<AsyncExecutor>>>,
    bundles: HandleTable<RecordedBundle>,
}

fn partition(kind: &'static str, source: PartitionError) -> BridgeError {
    BridgeError::Partition { kind, source }
}

fn bundle(kind: &'static str, source: redstone_gpu::BundleError) -> BridgeError {
    BridgeError::Bundle { kind, source }
}

fn executor_error(kind: &'static str, source: ExecutorError) -> BridgeError {
    BridgeError::Executor { kind, source }
}

fn argument(message: impl Into<String>) -> BridgeError {
    BridgeError::Argument {
        message: message.into(),
    }
}

/// Log one rejected export call. Handle noise is a debug line (Java's `close()` paths and the
/// per-frame fallback call these repeatedly); everything else is a warning.
fn log_export(context: &str, error: &BridgeError) {
    let level = if error.is_handle_noise() || matches!(error, BridgeError::NotInitialized) {
        Level::Debug
    } else {
        Level::Warn
    };
    redstone_diag::log(level, format!("[dx12-native] {context} failed: {error}"));
}

/// Run a state operation and log its typed failure; returns `default` on error (the ABI's
/// false/0 contract).
fn export_or<T: Copy>(context: &str, default: T, f: impl FnOnce() -> Result<T, BridgeError>) -> T {
    match f() {
        Ok(value) => value,
        Err(error) => {
            log_export(context, &error);
            default
        }
    }
}

/// `dx12AsyncDescriptorCreate`.
pub(crate) fn descriptor_create(workers: i32) -> u64 {
    export_or("dx12AsyncDescriptorCreate", 0, || {
        state::with_bridge(|bridge| bridge.p33_descriptor_create(workers))
    })
}

/// `dx12AsyncDescriptorDestroy`: a stale handle is a no-op with a debug line (destructor path).
pub(crate) fn descriptor_destroy(handle: u64) {
    if handle == 0 {
        return;
    }
    if let Err(error) = state::with_bridge(|bridge| bridge.p33_descriptor_destroy(handle)) {
        log_export("dx12AsyncDescriptorDestroy", &error);
    }
}

/// `dx12AsyncDescriptorRegionBase`.
pub(crate) fn descriptor_region_base(handle: u64, frame_slot: i32, worker: i32) -> i32 {
    export_or("dx12AsyncDescriptorRegionBase", -1, || {
        state::with_bridge(|bridge| bridge.p33_descriptor_region_base(handle, frame_slot, worker))
    })
}

/// `dx12AsyncDescriptorAllocate`.
pub(crate) fn descriptor_allocate(handle: u64, frame_slot: i32, worker: i32, count: i32) -> i32 {
    export_or("dx12AsyncDescriptorAllocate", -1, || {
        state::with_bridge(|bridge| {
            bridge.p33_descriptor_allocate(handle, frame_slot, worker, count)
        })
    })
}

/// `dx12AsyncDescriptorResetFrame`: best effort, a stale allocator is a debug line.
pub(crate) fn descriptor_reset_frame(handle: u64, frame_slot: i32) {
    if let Err(error) = state::with_bridge(|bridge| {
        bridge
            .p33_descriptor_reset_frame(handle, frame_slot)
            .map(|_| ())
    }) {
        log_export("dx12AsyncDescriptorResetFrame", &error);
    }
}

/// `dx12AsyncDescriptorGpuHandle`.
pub(crate) fn descriptor_gpu_handle(handle: u64, slot: i32) -> u64 {
    export_or("dx12AsyncDescriptorGpuHandle", 0, || {
        state::with_bridge(|bridge| bridge.p33_descriptor_gpu_handle(handle, slot))
    })
}

/// `dx12AsyncDescriptorWriteCBV`.
pub(crate) fn descriptor_write_cbv(
    handle: u64,
    slot: i32,
    buffer: u64,
    offset: i64,
    size: i64,
) -> bool {
    export_or("dx12AsyncDescriptorWriteCBV", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_descriptor_write_cbv(handle, slot, buffer, offset, size)
        })
    })
}

/// `dx12AsyncDescriptorWriteSRV`.
pub(crate) fn descriptor_write_srv(handle: u64, slot: i32, view: u64) -> bool {
    export_or("dx12AsyncDescriptorWriteSRV", false, || {
        state::with_bridge(|bridge| bridge.p33_descriptor_write_srv(handle, slot, view))
    })
}

/// `dx12AsyncBundlePoolCreate`.
pub(crate) fn pool_create(workers: i32) -> u64 {
    export_or("dx12AsyncBundlePoolCreate", 0, || {
        state::with_bridge(|bridge| bridge.p33_pool_create(workers))
    })
}

/// `dx12AsyncBundlePoolDestroy`.
pub(crate) fn pool_destroy(handle: u64) {
    if handle == 0 {
        return;
    }
    if let Err(error) = state::with_bridge(|bridge| bridge.p33_pool_destroy(handle)) {
        log_export("dx12AsyncBundlePoolDestroy", &error);
    }
}

/// `dx12AsyncBundleBegin`.
pub(crate) fn bundle_begin(pool: u64, worker: i32, frame_slot: i32, frame_value: i64) -> bool {
    export_or("dx12AsyncBundleBegin", false, || {
        state::with_bridge(|bridge| bridge.p33_bundle_begin(pool, worker, frame_slot, frame_value))
    })
}

/// `dx12AsyncBundleEnd`: returns the recorded bundle's opaque handle, or 0.
pub(crate) fn bundle_end(pool: u64, worker: i32) -> u64 {
    export_or("dx12AsyncBundleEnd", 0, || {
        state::with_bridge(|bridge| bridge.p33_bundle_end(pool, worker))
    })
}

/// `dx12AsyncBundleSetPipelineState`.
pub(crate) fn bundle_set_pipeline(pool: u64, worker: i32, pipeline: u64, has_depth: bool) -> bool {
    export_or("dx12AsyncBundleSetPipelineState", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_set_pipeline(pool, worker, pipeline, has_depth)
        })
    })
}

/// `dx12AsyncBundleSetDescriptorTable`.
pub(crate) fn bundle_set_descriptor_table(
    pool: u64,
    worker: i32,
    slot: i32,
    gpu_handle: i64,
) -> bool {
    export_or("dx12AsyncBundleSetDescriptorTable", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_set_descriptor_table(pool, worker, slot, gpu_handle)
        })
    })
}

/// `dx12AsyncBundleSetVertexBuffer`.
pub(crate) fn bundle_set_vertex_buffer(
    pool: u64,
    worker: i32,
    slot: i32,
    buffer: u64,
    offset: i64,
    stride: i32,
) -> bool {
    export_or("dx12AsyncBundleSetVertexBuffer", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_set_vertex_buffer(pool, worker, slot, buffer, offset, stride)
        })
    })
}

/// `dx12AsyncBundleSetIndexBuffer`.
pub(crate) fn bundle_set_index_buffer(
    pool: u64,
    worker: i32,
    buffer: u64,
    index_type: i32,
) -> bool {
    export_or("dx12AsyncBundleSetIndexBuffer", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_set_index_buffer(pool, worker, buffer, index_type)
        })
    })
}

/// `dx12AsyncBundleDrawIndexed`.
pub(crate) fn bundle_draw_indexed(
    pool: u64,
    worker: i32,
    index_count: i32,
    instance_count: i32,
    first_index: i32,
    base_vertex: i32,
    first_instance: i32,
) -> bool {
    export_or("dx12AsyncBundleDrawIndexed", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_draw_indexed(
                pool,
                worker,
                index_count,
                instance_count,
                first_index,
                base_vertex,
                first_instance,
            )
        })
    })
}

/// `dx12AsyncBundleDraw`.
pub(crate) fn bundle_draw(
    pool: u64,
    worker: i32,
    vertex_count: i32,
    instance_count: i32,
    first_vertex: i32,
    first_instance: i32,
) -> bool {
    export_or("dx12AsyncBundleDraw", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_draw(
                pool,
                worker,
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
            )
        })
    })
}

/// `dx12AsyncBundleDrawIndexedIndirect`.
pub(crate) fn bundle_draw_indexed_indirect(
    pool: u64,
    worker: i32,
    commands: u64,
    offset: i64,
    draw_count: i32,
) -> bool {
    export_or("dx12AsyncBundleDrawIndexedIndirect", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_draw_indexed_indirect(pool, worker, commands, offset, draw_count)
        })
    })
}

/// The packed parallel arrays of `dx12AsyncBundleRecordPartition{,Shared}`.
#[allow(clippy::too_many_arguments)]
pub(crate) struct RecordPartition<'a> {
    pub(crate) base_slot: i32,
    pub(crate) bindings_per_draw: i32,
    pub(crate) start_draw: i32,
    pub(crate) count: i32,
    pub(crate) binding_type: &'a [i32],
    pub(crate) binding_buffer: &'a [i64],
    pub(crate) binding_offset: &'a [i64],
    pub(crate) binding_length: &'a [i64],
    pub(crate) binding_view: &'a [i64],
    pub(crate) index_buffer: &'a [i64],
    pub(crate) index_type: &'a [i32],
    pub(crate) index_count: &'a [i32],
    pub(crate) first_index: &'a [i32],
    pub(crate) base_vertex: &'a [i32],
    pub(crate) vertex_slot: &'a [i32],
    pub(crate) vertex_buffer: &'a [i64],
    pub(crate) vertex_offset: &'a [i64],
    pub(crate) vertex_stride: &'a [i32],
    /// `true` for `RecordPartitionShared`: read only draw 0's descriptor block, write it once.
    pub(crate) shared: bool,
}

/// `dx12AsyncBundleRecordPartition` / `...Shared`.
pub(crate) fn bundle_record_partition(
    alloc: u64,
    pool: u64,
    worker: i32,
    arrays: RecordPartition<'_>,
) -> bool {
    export_or("dx12AsyncBundleRecordPartition", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_bundle_record_partition(alloc, pool, worker, &arrays)
        })
    })
}

/// `dx12ExecuteBundle`.
pub(crate) fn execute_bundle(ctx: u64, bundle: u64) -> bool {
    export_or("dx12ExecuteBundle", false, || {
        state::with_bridge(|bridge| bridge.p33_execute_bundle(ctx, bundle))
    })
}

/// `dx12AsyncPrepareCBVBuffers` / `dx12AsyncPrepareIndexBuffers`.
pub(crate) fn prepare_buffers(ctx: u64, buffers: &[i64], index: bool) -> bool {
    export_or("dx12AsyncPrepareBuffers", false, || {
        state::with_bridge(|bridge| {
            bridge.p33_prepare_buffers(
                ctx,
                buffers,
                if index {
                    redstone_gpu::ResourceUse::Index
                } else {
                    redstone_gpu::ResourceUse::VertexOrConstant
                },
            )
        })
    })
}

/// `dx12AsyncPrepareTextureViews`.
pub(crate) fn prepare_texture_views(ctx: u64, views: &[i64]) -> bool {
    export_or("dx12AsyncPrepareTextureViews", false, || {
        state::with_bridge(|bridge| bridge.p33_prepare_texture_views(ctx, views))
    })
}

/// `dx12AsyncCurrentFrameSlot`.
pub(crate) fn current_frame_slot(ctx: u64) -> i32 {
    export_or("dx12AsyncCurrentFrameSlot", -1, || {
        state::with_bridge(|bridge| bridge.p33_current_frame_slot(ctx))
    })
}

/// `dx12AsyncCurrentFrameValue`.
pub(crate) fn current_frame_value(ctx: u64) -> i64 {
    export_or("dx12AsyncCurrentFrameValue", -1, || {
        state::with_bridge(|bridge| bridge.p33_current_frame_value(ctx))
    })
}

/// `dx12AsyncFenceCreate`.
pub(crate) fn fence_create() -> u64 {
    export_or("dx12AsyncFenceCreate", 0, || {
        state::with_bridge(Bridge::p33_fence_create)
    })
}

fn fence_manager(handle: u64) -> Result<Arc<AsyncFenceManager>, BridgeError> {
    state::with_bridge(|bridge| bridge.parallel.fences.get(handle).cloned())
}

/// `dx12AsyncFenceDestroy`: drop outside the bridge lock; the manager's `Drop` joins the monitor.
pub(crate) fn fence_destroy(handle: u64) {
    if handle == 0 {
        return;
    }
    match state::with_bridge(|bridge| bridge.parallel.fences.take(handle)) {
        Ok(manager) => {
            let stats = manager.stats();
            evidence(format!(
                "[dx12-async] fence manager destroyed: callbacks={} pending={} completed={} \
                 timedOut={} avgWait={}us",
                stats.total_callbacks,
                stats.pending_callbacks,
                stats.completed_callbacks,
                stats.timed_out_callbacks,
                stats.avg_wait_us
            ));
            drop(manager);
        }
        Err(error) => log_export("dx12AsyncFenceDestroy", &error),
    }
}

/// `dx12AsyncFenceSignal`.
pub(crate) fn fence_signal(handle: u64, value: u64) -> bool {
    export_or("dx12AsyncFenceSignal", false, || {
        let manager = fence_manager(handle)?;
        manager
            .signal(value)
            .map(|()| true)
            .map_err(|source| BridgeError::Device { source })
    })
}

/// `dx12AsyncFenceWait`: a timeout is `false`, never an error.
pub(crate) fn fence_wait(handle: u64, value: u64, timeout_ms: i64) -> bool {
    export_or("dx12AsyncFenceWait", false, || {
        let manager = fence_manager(handle)?;
        Ok(manager.wait(value, timeout_millis(timeout_ms)))
    })
}

/// `dx12AsyncFenceIsComplete`.
pub(crate) fn fence_is_complete(handle: u64, value: u64) -> bool {
    export_or("dx12AsyncFenceIsComplete", false, || {
        let manager = fence_manager(handle)?;
        Ok(manager.is_complete(value))
    })
}

/// `dx12AsyncFenceRegisterCallback`: the callback is invoked off-thread by the monitor.
pub(crate) fn fence_register_callback(
    handle: u64,
    value: u64,
    timeout_ms: i64,
    callback: FenceCallback,
) -> bool {
    export_or("dx12AsyncFenceRegisterCallback", false, || {
        let manager = fence_manager(handle)?;
        Ok(manager.register_callback(value, timeout_millis(timeout_ms), callback))
    })
}

fn timeout_millis(value: i64) -> u64 {
    // The ABI's negative timeout means "no timeout" (the oracle's `< 0 ? 0`).
    u64::try_from(value).unwrap_or(0)
}

/// `dx12AsyncExecutorCreate`.
pub(crate) fn executor_create() -> u64 {
    export_or("dx12AsyncExecutorCreate", 0, || {
        state::with_bridge(Bridge::p33_executor_create)
    })
}

fn executor_slot(handle: u64) -> Result<Arc<Mutex<AsyncExecutor>>, BridgeError> {
    state::with_bridge(|bridge| bridge.parallel.executors.get(handle).cloned())
}

fn executor_lock(executor: &Arc<Mutex<AsyncExecutor>>) -> std::sync::MutexGuard<'_, AsyncExecutor> {
    executor
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `dx12AsyncExecutorDestroy`: wait the last frame out (bounded) outside the bridge lock.
pub(crate) fn executor_destroy(handle: u64) {
    if handle == 0 {
        return;
    }
    match state::with_bridge(|bridge| bridge.parallel.executors.take(handle)) {
        Ok(executor) => {
            match Arc::try_unwrap(executor) {
                Ok(mutex) => {
                    let executor = mutex
                        .into_inner()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if !executor.wait_idle(std::time::Duration::from_secs(2)) {
                        redstone_diag::log(
                            Level::Warn,
                            "[dx12-async] executor destroy: the last frame did not complete within \
                             2 s; releasing anyway (D3D12 defers the GPU release)",
                        );
                    }
                    drop(executor);
                }
                Err(shared) => {
                    // Another thread is inside a wait; the last `Arc` drop runs the executor's
                    // teardown. Nothing else is safe to do from here.
                    drop(shared);
                }
            }
        }
        Err(error) => log_export("dx12AsyncExecutorDestroy", &error),
    }
}

/// `dx12AsyncExecutorTryBeginFrame`.
pub(crate) fn executor_try_begin(handle: u64) -> bool {
    export_or("dx12AsyncExecutorTryBeginFrame", false, || {
        let executor = executor_slot(handle)?;
        let mut guard = executor_lock(&executor);
        guard
            .try_begin_frame()
            .map_err(|source| executor_error("dx12AsyncExecutorTryBeginFrame", source))
    })
}

/// `dx12AsyncExecutorAddBundle`.
pub(crate) fn executor_add_bundle(handle: u64, bundle: u64) -> bool {
    export_or("dx12AsyncExecutorAddBundle", false, || {
        let list = state::with_bridge(|bridge| {
            bridge
                .parallel
                .bundles
                .get(bundle)
                .map(|record| record.list.clone())
        })?;
        let executor = executor_slot(handle)?;
        let mut guard = executor_lock(&executor);
        guard
            .add_bundle(&list)
            .map(|()| true)
            .map_err(|source| executor_error("dx12AsyncExecutorAddBundle", source))
    })
}

/// `dx12AsyncExecutorAddTransition`.
pub(crate) fn executor_add_transition(
    handle: u64,
    object: u64,
    state_before: i32,
    state_after: i32,
) -> bool {
    export_or("dx12AsyncExecutorAddTransition", false, || {
        let resource = state::with_bridge(|bridge| bridge.p33_resource_raw(object))?;
        let before = u32::try_from(state_before)
            .map_err(|_| argument(format!("stateBefore {state_before} is negative")))?;
        let after = u32::try_from(state_after)
            .map_err(|_| argument(format!("stateAfter {state_after} is negative")))?;
        let executor = executor_slot(handle)?;
        let mut guard = executor_lock(&executor);
        guard
            .add_transition(&resource, before, after)
            .map(|()| true)
            .map_err(|source| executor_error("dx12AsyncExecutorAddTransition", source))
    })
}

/// `dx12AsyncExecutorEndFrame`.
pub(crate) fn executor_end_frame(handle: u64) -> u64 {
    export_or("dx12AsyncExecutorEndFrame", 0, || {
        let executor = executor_slot(handle)?;
        let mut guard = executor_lock(&executor);
        guard
            .end_frame()
            .map_err(|source| executor_error("dx12AsyncExecutorEndFrame", source))
    })
}

/// `dx12AsyncExecutorLastFenceValue`.
pub(crate) fn executor_last_fence(handle: u64) -> u64 {
    export_or("dx12AsyncExecutorLastFenceValue", 0, || {
        let executor = executor_slot(handle)?;
        let guard = executor_lock(&executor);
        Ok(guard.last_fence_value())
    })
}

/// `dx12AsyncExecutorIsFrameInProgress`.
pub(crate) fn executor_is_frame_in_progress(handle: u64) -> bool {
    export_or("dx12AsyncExecutorIsFrameInProgress", false, || {
        let executor = executor_slot(handle)?;
        let guard = executor_lock(&executor);
        Ok(guard.is_frame_in_progress())
    })
}

/// `dx12AsyncExecutorWaitFrame`: blocks outside the bridge lock.
pub(crate) fn executor_wait_frame(handle: u64, fence_value: i64, timeout_ms: i64) -> bool {
    export_or("dx12AsyncExecutorWaitFrame", false, || {
        let executor = executor_slot(handle)?;
        let guard = executor_lock(&executor);
        let value = if fence_value < 0 {
            0
        } else {
            fence_value as u64
        };
        Ok(guard.wait_frame(value, timeout_millis(timeout_ms)))
    })
}

// ---------------------------------------------------------------------------
// Bridge methods
// ---------------------------------------------------------------------------

impl Bridge {
    fn p33_descriptor_create(&mut self, workers: i32) -> Result<u64, BridgeError> {
        let workers = u32::try_from(workers)
            .map_err(|_| argument(format!("workerCount {workers} is negative")))?;
        let heap = {
            let session = self.session.as_ref().ok_or(BridgeError::NotInitialized)?;
            Arc::clone(&session.draw_heap)
        };
        let allocator = PartitionedDescriptorAllocator::new(heap, workers)
            .map_err(|source| partition("dx12AsyncDescriptorCreate", source))?;
        let layout = allocator.layout();
        let handle = self.parallel.descriptors.insert(Arc::new(allocator));
        evidence(format!(
            "[dx12-async] descriptor allocator ready: handle=0x{handle:016X} workers={} \
             frameSlots={} syncReserve={} slotsPerRegion={} heapSlots={}",
            layout.workers(),
            layout.frame_slots(),
            layout.sync_reserve(),
            layout.slots_per_region(),
            self.session
                .as_ref()
                .map_or(0, |session| session.draw_heap.slots()),
        ));
        Ok(handle)
    }

    fn p33_descriptor_destroy(&mut self, handle: u64) -> Result<(), BridgeError> {
        let allocator = self.parallel.descriptors.take(handle)?;
        evidence(format!(
            "[dx12-async] descriptor allocator destroyed: handle=0x{handle:016X} workers={} \
             regions={}",
            allocator.workers(),
            allocator.frame_slots() * allocator.workers(),
        ));
        Ok(())
    }

    fn p33_descriptor_region_base(
        &self,
        handle: u64,
        frame_slot: i32,
        worker: i32,
    ) -> Result<i32, BridgeError> {
        let allocator = self.parallel.descriptors.get(handle)?;
        let frame_slot = u32::try_from(frame_slot)
            .map_err(|_| argument(format!("frameSlot {frame_slot} is negative")))?;
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        allocator
            .region_base(frame_slot, worker)
            .map(|slot| slot as i32)
            .map_err(|source| partition("dx12AsyncDescriptorRegionBase", source))
    }

    fn p33_descriptor_allocate(
        &self,
        handle: u64,
        frame_slot: i32,
        worker: i32,
        count: i32,
    ) -> Result<i32, BridgeError> {
        let allocator = self.parallel.descriptors.get(handle)?;
        let frame_slot = u32::try_from(frame_slot)
            .map_err(|_| argument(format!("frameSlot {frame_slot} is negative")))?;
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let count =
            u32::try_from(count).map_err(|_| argument(format!("count {count} is negative")))?;
        allocator
            .allocate(frame_slot, worker, count)
            .map(|slot| slot as i32)
            .map_err(|source| partition("dx12AsyncDescriptorAllocate", source))
    }

    fn p33_descriptor_reset_frame(&self, handle: u64, frame_slot: i32) -> Result<(), BridgeError> {
        let allocator = self.parallel.descriptors.get(handle)?;
        let frame_slot = u32::try_from(frame_slot)
            .map_err(|_| argument(format!("frameSlot {frame_slot} is negative")))?;
        allocator
            .reset_frame(frame_slot)
            .map_err(|source| partition("dx12AsyncDescriptorResetFrame", source))
    }

    fn p33_descriptor_gpu_handle(&self, handle: u64, slot: i32) -> Result<u64, BridgeError> {
        let allocator = self.parallel.descriptors.get(handle)?;
        let slot = u32::try_from(slot).map_err(|_| argument(format!("slot {slot} is negative")))?;
        allocator
            .gpu_handle_u64(slot)
            .map_err(|source| partition("dx12AsyncDescriptorGpuHandle", source))
    }

    fn p33_descriptor_write_cbv(
        &self,
        handle: u64,
        slot: i32,
        buffer: u64,
        offset: i64,
        size: i64,
    ) -> Result<bool, BridgeError> {
        let allocator = self.parallel.descriptors.get(handle)?;
        let device = &self
            .session
            .as_ref()
            .ok_or(BridgeError::NotInitialized)?
            .device;
        let buffer = state::buffer_object(&self.objects, buffer, "dx12AsyncDescriptorWriteCBV")?;
        let slot = u32::try_from(slot).map_err(|_| argument(format!("slot {slot} is negative")))?;
        let offset =
            u64::try_from(offset).map_err(|_| argument(format!("offset {offset} is negative")))?;
        let size = u64::try_from(size).map_err(|_| argument(format!("size {size} is negative")))?;
        allocator
            .write_cbv(device, slot, buffer, offset, size)
            .map(|()| true)
            .map_err(|source| partition("dx12AsyncDescriptorWriteCBV", source))
    }

    fn p33_descriptor_write_srv(
        &self,
        handle: u64,
        slot: i32,
        view: u64,
    ) -> Result<bool, BridgeError> {
        let allocator = self.parallel.descriptors.get(handle)?;
        let device = &self
            .session
            .as_ref()
            .ok_or(BridgeError::NotInitialized)?
            .device;
        let slot = u32::try_from(slot).map_err(|_| argument(format!("slot {slot} is negative")))?;
        let view = match self.objects.get(view)? {
            Object::TextureView { view, .. } => view,
            other => {
                return Err(BridgeError::WrongKind {
                    handle: view,
                    expected: "texture view",
                    actual: other.kind(),
                });
            }
        };
        allocator
            .write_srv(device, slot, view)
            .map(|()| true)
            .map_err(|source| partition("dx12AsyncDescriptorWriteSRV", source))
    }

    fn p33_pool_create(&mut self, workers: i32) -> Result<u64, BridgeError> {
        let workers = u32::try_from(workers)
            .map_err(|_| argument(format!("workerCount {workers} is negative")))?;
        let session = self.session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let heap = session.draw_heap.raw().clone();
        let pool = BundlePool::create(&session.device, &heap, workers)
            .map_err(|source| bundle("dx12AsyncBundlePoolCreate", source))?;
        let handle = self.parallel.pools.insert(Arc::new(pool));
        evidence(format!(
            "[dx12-async] bundle recorder pool ready: handle=0x{handle:016X} workers={workers} \
             slotsPerWorker={} (bundle frame slots x batches)",
            redstone_gpu::BUNDLE_SLOTS_PER_WORKER,
        ));
        Ok(handle)
    }

    fn p33_pool_destroy(&mut self, handle: u64) -> Result<(), BridgeError> {
        let pool = self.parallel.pools.take(handle)?;
        evidence(format!(
            "[dx12-async] bundle recorder pool destroyed: handle=0x{handle:016X} workers={}",
            pool.worker_count()
        ));
        Ok(())
    }

    fn p33_bundle_begin(
        &self,
        pool: u64,
        worker: i32,
        frame_slot: i32,
        frame_value: i64,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let frame_slot = u32::try_from(frame_slot)
            .map_err(|_| argument(format!("frameSlot {frame_slot} is negative")))?;
        let frame_value = u64::try_from(frame_value)
            .map_err(|_| argument(format!("frameValue {frame_value} is negative")))?;
        pool.with_recorder(worker, |recorder| recorder.begin(frame_slot, frame_value))
            .map_err(|source| bundle("dx12AsyncBundleBegin", source))?
            .map_err(|source| bundle("dx12AsyncBundleBegin", source))?;
        Ok(true)
    }

    fn p33_bundle_end(&mut self, pool: u64, worker: i32) -> Result<u64, BridgeError> {
        let pool_arc = self.parallel.pools.get(pool)?.clone();
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let list = pool_arc
            .with_recorder(worker, |recorder| recorder.end())
            .map_err(|source| bundle("dx12AsyncBundleEnd", source))?
            .map_err(|source| bundle("dx12AsyncBundleEnd", source))?;
        let handle = self
            .parallel
            .bundles
            .insert(RecordedBundle { list, pool, worker });
        if let Ok(record) = self.parallel.bundles.get(handle) {
            diag!(
                Level::Debug,
                "[dx12-async] bundle recorded: handle=0x{handle:016X} pool=0x{:016X} worker={}",
                record.pool,
                record.worker
            );
        }
        Ok(handle)
    }

    fn p33_bundle_set_pipeline(
        &self,
        pool: u64,
        worker: i32,
        pipeline: u64,
        has_depth: bool,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let pipeline = Arc::clone(&self.pipelines.get(pipeline)?.pipeline);
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        pool.with_recorder(worker, |recorder| {
            recorder.set_pipeline_state(&pipeline, has_depth)
        })
        .map_err(|source| bundle("dx12AsyncBundleSetPipelineState", source))?
        .map_err(|source| bundle("dx12AsyncBundleSetPipelineState", source))?;
        Ok(true)
    }

    fn p33_bundle_set_descriptor_table(
        &self,
        pool: u64,
        worker: i32,
        slot: i32,
        gpu_handle: i64,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let slot = u32::try_from(slot).map_err(|_| argument(format!("slot {slot} is negative")))?;
        let gpu_handle = u64::try_from(gpu_handle)
            .map_err(|_| argument(format!("gpuHandle {gpu_handle} is negative")))?;
        pool.with_recorder(worker, |recorder| {
            recorder.set_descriptor_table(slot, gpu_handle)
        })
        .map_err(|source| bundle("dx12AsyncBundleSetDescriptorTable", source))?
        .map_err(|source| bundle("dx12AsyncBundleSetDescriptorTable", source))?;
        Ok(true)
    }

    fn p33_bundle_set_vertex_buffer(
        &self,
        pool: u64,
        worker: i32,
        slot: i32,
        buffer: u64,
        offset: i64,
        stride: i32,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let buffer = state::buffer_object(&self.objects, buffer, "dx12AsyncBundleSetVertexBuffer")?;
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let slot = u32::try_from(slot).map_err(|_| argument(format!("slot {slot} is negative")))?;
        let offset =
            u64::try_from(offset).map_err(|_| argument(format!("offset {offset} is negative")))?;
        let stride =
            u32::try_from(stride).map_err(|_| argument(format!("stride {stride} is negative")))?;
        pool.with_recorder(worker, |recorder| {
            recorder.set_vertex_buffer(slot, buffer, offset, stride)
        })
        .map_err(|source| bundle("dx12AsyncBundleSetVertexBuffer", source))?
        .map_err(|source| bundle("dx12AsyncBundleSetVertexBuffer", source))?;
        Ok(true)
    }

    fn p33_bundle_set_index_buffer(
        &self,
        pool: u64,
        worker: i32,
        buffer: u64,
        index_type: i32,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let buffer = state::buffer_object(&self.objects, buffer, "dx12AsyncBundleSetIndexBuffer")?;
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        pool.with_recorder(worker, |recorder| {
            recorder.set_index_buffer(buffer, index_type)
        })
        .map_err(|source| bundle("dx12AsyncBundleSetIndexBuffer", source))?
        .map_err(|source| bundle("dx12AsyncBundleSetIndexBuffer", source))?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn p33_bundle_draw_indexed(
        &self,
        pool: u64,
        worker: i32,
        index_count: i32,
        instance_count: i32,
        first_index: i32,
        base_vertex: i32,
        first_instance: i32,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let to_u32 = |value: i32, what: &'static str| {
            u32::try_from(value).map_err(|_| argument(format!("{what} {value} is negative")))
        };
        let index_count = to_u32(index_count, "indexCount")?;
        let instance_count = to_u32(instance_count, "instanceCount")?;
        let first_index = to_u32(first_index, "firstIndex")?;
        let first_instance = to_u32(first_instance, "firstInstance")?;
        pool.with_recorder(worker, |recorder| {
            recorder.draw_indexed(
                index_count,
                instance_count,
                first_index,
                base_vertex,
                first_instance,
            )
        })
        .map_err(|source| bundle("dx12AsyncBundleDrawIndexed", source))?
        .map_err(|source| bundle("dx12AsyncBundleDrawIndexed", source))?;
        Ok(true)
    }

    fn p33_bundle_draw(
        &self,
        pool: u64,
        worker: i32,
        vertex_count: i32,
        instance_count: i32,
        first_vertex: i32,
        first_instance: i32,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let to_u32 = |value: i32, what: &'static str| {
            u32::try_from(value).map_err(|_| argument(format!("{what} {value} is negative")))
        };
        let vertex_count = to_u32(vertex_count, "vertexCount")?;
        let instance_count = to_u32(instance_count, "instanceCount")?;
        let first_vertex = to_u32(first_vertex, "firstVertex")?;
        let first_instance = to_u32(first_instance, "firstInstance")?;
        pool.with_recorder(worker, |recorder| {
            recorder.draw(vertex_count, instance_count, first_vertex, first_instance)
        })
        .map_err(|source| bundle("dx12AsyncBundleDraw", source))?
        .map_err(|source| bundle("dx12AsyncBundleDraw", source))?;
        Ok(true)
    }

    fn p33_bundle_draw_indexed_indirect(
        &self,
        pool: u64,
        worker: i32,
        commands: u64,
        offset: i64,
        draw_count: i32,
    ) -> Result<bool, BridgeError> {
        let pool = self.parallel.pools.get(pool)?.clone();
        let commands = state::buffer_object(
            &self.objects,
            commands,
            "dx12AsyncBundleDrawIndexedIndirect",
        )?;
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let offset =
            u64::try_from(offset).map_err(|_| argument(format!("offset {offset} is negative")))?;
        let draw_count = u32::try_from(draw_count)
            .map_err(|_| argument(format!("drawCount {draw_count} is negative")))?;
        pool.with_recorder(worker, |recorder| {
            recorder.draw_indexed_indirect(commands, offset, draw_count)
        })
        .map_err(|source| bundle("dx12AsyncBundleDrawIndexedIndirect", source))?
        .map_err(|source| bundle("dx12AsyncBundleDrawIndexedIndirect", source))?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn p33_bundle_record_partition(
        &self,
        alloc: u64,
        pool: u64,
        worker: i32,
        arrays: &RecordPartition<'_>,
    ) -> Result<bool, BridgeError> {
        let allocator = self.parallel.descriptors.get(alloc)?.clone();
        let pool = self.parallel.pools.get(pool)?.clone();
        let device = &self
            .session
            .as_ref()
            .ok_or(BridgeError::NotInitialized)?
            .device;
        let worker =
            u32::try_from(worker).map_err(|_| argument(format!("worker {worker} is negative")))?;
        let base_slot = u32::try_from(arrays.base_slot)
            .map_err(|_| argument(format!("baseSlot {} is negative", arrays.base_slot)))?;
        let bc = u32::try_from(arrays.bindings_per_draw)
            .map_err(|_| argument(format!("bc {} is negative", arrays.bindings_per_draw)))?;
        let start_draw = u32::try_from(arrays.start_draw)
            .map_err(|_| argument(format!("startDraw {} is negative", arrays.start_draw)))?;
        let count = u32::try_from(arrays.count)
            .map_err(|_| argument(format!("count {} is negative", arrays.count)))?;
        if bc == 0 || count == 0 {
            return Err(argument("bc and count must be positive"));
        }
        // The arrays are indexed as draw * bc + binding; validate the whole accessed window so a
        // short Java array is a typed rejection instead of a Rust panic (the oracle read without
        // bounds checks).
        let draws = start_draw
            .checked_add(count)
            .ok_or_else(|| argument("startDraw + count overflows"))?;
        let bindings = draws
            .checked_mul(bc)
            .ok_or_else(|| argument("(startDraw + count) * bc overflows"))?;
        let needed_bindings = bindings as usize;
        let needed_draws = draws as usize;
        check_len("bType", arrays.binding_type.len(), bc as usize)?;
        check_len("bBuf", arrays.binding_buffer.len(), needed_bindings)?;
        check_len("bOff", arrays.binding_offset.len(), needed_bindings)?;
        check_len("bLen", arrays.binding_length.len(), needed_bindings)?;
        check_len("bView", arrays.binding_view.len(), needed_bindings)?;
        check_len("idxBuf", arrays.index_buffer.len(), needed_draws)?;
        check_len("idxType", arrays.index_type.len(), needed_draws)?;
        check_len("idxCount", arrays.index_count.len(), needed_draws)?;
        check_len("firstIdx", arrays.first_index.len(), needed_draws)?;
        check_len("baseVert", arrays.base_vertex.len(), needed_draws)?;
        check_len("vbSlot", arrays.vertex_slot.len(), needed_draws)?;
        check_len("vbBuf", arrays.vertex_buffer.len(), needed_draws)?;
        check_len("vbOff", arrays.vertex_offset.len(), needed_draws)?;
        check_len("vbStride", arrays.vertex_stride.len(), needed_draws)?;

        let objects = &self.objects;
        let bc_usize = bc as usize;
        let count_usize = count as usize;
        let start_usize = start_draw as usize;
        let shared = arrays.shared;
        // Binding block offsets: shared reads draw 0's block for every draw.
        let binding_index = |draw: usize, binding: usize| -> usize {
            if shared {
                binding
            } else {
                (start_usize + draw) * bc_usize + binding
            }
        };
        // Dense CBV/SRV counts, in binding order (the root signature layout).
        let mut cbv_count = 0usize;
        let mut srv_count = 0usize;
        for kind in arrays.binding_type.iter().take(bc_usize) {
            if *kind == 0 {
                cbv_count += 1;
            } else {
                srv_count += 1;
            }
        }
        // Which CBVs vary across the batch (the oracle's P64 varyMask). Shared mode writes one
        // block, so nothing varies by definition.
        let mut vary = vec![false; cbv_count];
        if !shared {
            let mut cbv_index = 0usize;
            for binding in 0..bc_usize {
                if arrays.binding_type[binding] != 0 {
                    continue;
                }
                let first = binding_index(0, binding);
                for draw in 1..count_usize {
                    let other = binding_index(draw, binding);
                    if arrays.binding_buffer[first] != arrays.binding_buffer[other]
                        || arrays.binding_offset[first] != arrays.binding_offset[other]
                    {
                        vary[cbv_index] = true;
                        break;
                    }
                }
                cbv_index += 1;
            }
        }
        // A uniform vertex/index binding needs one `IASet*` pair for the whole batch.
        let mut uniform = true;
        for draw in 1..count_usize {
            let first = start_usize;
            let other = start_usize + draw;
            if arrays.index_buffer[first] != arrays.index_buffer[other]
                || arrays.index_type[first] != arrays.index_type[other]
                || arrays.vertex_buffer[first] != arrays.vertex_buffer[other]
                || arrays.vertex_offset[first] != arrays.vertex_offset[other]
                || arrays.vertex_stride[first] != arrays.vertex_stride[other]
                || arrays.vertex_slot[first] != arrays.vertex_slot[other]
            {
                uniform = false;
                break;
            }
        }

        let set_constant_buffers = |recorder: &mut redstone_gpu::BundleRecorder,
                                    only_constant: bool|
         -> Result<(), BridgeError> {
            let mut cbv_index = 0usize;
            for binding in 0..bc_usize {
                if arrays.binding_type[binding] != 0 {
                    continue;
                }
                let should_set = if only_constant {
                    !vary[cbv_index]
                } else {
                    vary[cbv_index]
                };
                if should_set {
                    let index = binding_index(0, binding);
                    let buffer = state::buffer_object(
                        objects,
                        arrays.binding_buffer[index] as u64,
                        "dx12AsyncBundleRecordPartition CBV",
                    )?;
                    let offset = u64::try_from(arrays.binding_offset[index]).map_err(|_| {
                        argument(format!(
                            "bOff[{}] = {} is negative",
                            index, arrays.binding_offset[index]
                        ))
                    })?;
                    recorder
                        .set_root_constant_buffer_view(
                            cbv_index as u32,
                            buffer.gpu_virtual_address() + offset,
                        )
                        .map_err(|source| bundle("dx12AsyncBundleRecordPartition", source))?;
                }
                cbv_index += 1;
            }
            Ok(())
        };

        let result = pool.with_recorder(worker, |recorder| -> Result<(), BridgeError> {
            // 1) SRV descriptors: one block, written once, into [baseSlot, baseSlot + srvCount).
            if srv_count > 0 {
                let mut srv_index = 0u32;
                for binding in 0..bc_usize {
                    if arrays.binding_type[binding] == 0 {
                        continue;
                    }
                    let index = binding_index(0, binding);
                    let view = match objects.get(arrays.binding_view[index] as u64)? {
                        Object::TextureView { view, .. } => view,
                        other => {
                            return Err(BridgeError::WrongKind {
                                handle: arrays.binding_view[index] as u64,
                                expected: "texture view",
                                actual: other.kind(),
                            });
                        }
                    };
                    allocator
                        .write_srv(device, base_slot + srv_index, view)
                        .map_err(|source| partition("dx12AsyncBundleRecordPartition", source))?;
                    srv_index += 1;
                }
                recorder
                    .set_descriptor_table(
                        cbv_count as u32,
                        allocator.gpu_handle_u64(base_slot).map_err(|source| {
                            partition("dx12AsyncBundleRecordPartition", source)
                        })?,
                    )
                    .map_err(|source| bundle("dx12AsyncBundleRecordPartition", source))?;
            }
            // 2) CBVs whose address is constant across the batch (root descriptors).
            set_constant_buffers(recorder, true)?;
            for draw in 0..count_usize {
                let absolute = start_usize + draw;
                // 3) Varying CBVs.
                if !shared {
                    let mut cbv_index = 0usize;
                    for binding in 0..bc_usize {
                        if arrays.binding_type[binding] != 0 {
                            continue;
                        }
                        if vary[cbv_index] {
                            let index = binding_index(draw, binding);
                            let buffer = state::buffer_object(
                                objects,
                                arrays.binding_buffer[index] as u64,
                                "dx12AsyncBundleRecordPartition CBV",
                            )?;
                            let offset =
                                u64::try_from(arrays.binding_offset[index]).map_err(|_| {
                                    argument(format!(
                                        "bOff[{index}] = {} is negative",
                                        arrays.binding_offset[index]
                                    ))
                                })?;
                            recorder
                                .set_root_constant_buffer_view(
                                    cbv_index as u32,
                                    buffer.gpu_virtual_address() + offset,
                                )
                                .map_err(|source| {
                                    bundle("dx12AsyncBundleRecordPartition", source)
                                })?;
                        }
                        cbv_index += 1;
                    }
                }
                // 4) Index/vertex buffers (uniform batch: once, before draw 0).
                if !uniform || draw == 0 {
                    let index_buffer = state::buffer_object(
                        objects,
                        arrays.index_buffer[absolute] as u64,
                        "dx12AsyncBundleRecordPartition index buffer",
                    )?;
                    recorder
                        .set_index_buffer(index_buffer, arrays.index_type[absolute])
                        .map_err(|source| bundle("dx12AsyncBundleRecordPartition", source))?;
                    let vertex_buffer = state::buffer_object(
                        objects,
                        arrays.vertex_buffer[absolute] as u64,
                        "dx12AsyncBundleRecordPartition vertex buffer",
                    )?;
                    let slot = u32::try_from(arrays.vertex_slot[absolute]).map_err(|_| {
                        argument(format!(
                            "vbSlot[{absolute}] = {} is negative",
                            arrays.vertex_slot[absolute]
                        ))
                    })?;
                    let offset = u64::try_from(arrays.vertex_offset[absolute]).map_err(|_| {
                        argument(format!(
                            "vbOff[{absolute}] = {} is negative",
                            arrays.vertex_offset[absolute]
                        ))
                    })?;
                    let stride = u32::try_from(arrays.vertex_stride[absolute]).map_err(|_| {
                        argument(format!(
                            "vbStride[{absolute}] = {} is negative",
                            arrays.vertex_stride[absolute]
                        ))
                    })?;
                    recorder
                        .set_vertex_buffer(slot, vertex_buffer, offset, stride)
                        .map_err(|source| bundle("dx12AsyncBundleRecordPartition", source))?;
                }
                // 5) One indexed draw per entry.
                let index_count = u32::try_from(arrays.index_count[absolute]).map_err(|_| {
                    argument(format!(
                        "idxCount[{absolute}] = {} is negative",
                        arrays.index_count[absolute]
                    ))
                })?;
                let first_index = u32::try_from(arrays.first_index[absolute]).map_err(|_| {
                    argument(format!(
                        "firstIdx[{absolute}] = {} is negative",
                        arrays.first_index[absolute]
                    ))
                })?;
                recorder
                    .draw_indexed(index_count, 1, first_index, arrays.base_vertex[absolute], 0)
                    .map_err(|source| bundle("dx12AsyncBundleRecordPartition", source))?;
            }
            Ok(())
        });
        // Unwind the nested results: pool/worker error, then the recorder's typed error.
        result.map_err(|source| bundle("dx12AsyncBundleRecordPartition", source))??;
        Ok(true)
    }

    fn p33_execute_bundle(&mut self, ctx: u64, bundle: u64) -> Result<bool, BridgeError> {
        let list = self.parallel.bundles.get(bundle)?.list.clone();
        let encoder = require_encoder_mut(&mut self.encoders, &self.objects, ctx)?;
        encoder
            .context
            .execute_bundle(&list)
            .map_err(|source| BridgeError::Command {
                kind: "dx12ExecuteBundle",
                source,
            })?;
        Ok(true)
    }

    fn p33_prepare_buffers(
        &mut self,
        ctx: u64,
        buffers: &[i64],
        target: redstone_gpu::ResourceUse,
    ) -> Result<bool, BridgeError> {
        let encoder = require_encoder_mut(&mut self.encoders, &self.objects, ctx)?;
        if !encoder.context.is_open() {
            return Err(argument(
                "dx12AsyncPrepare* requires an open command list (call it after dx12BeginCommandList)",
            ));
        }
        for handle in buffers {
            let handle = *handle as u64;
            let buffer = match self.objects.get(handle) {
                Ok(Object::Buffer(buffer)) => buffer,
                Ok(other) => {
                    redstone_diag::log(
                        Level::Debug,
                        format!(
                            "[dx12-async] prepare: handle 0x{handle:016X} is a {}, not a buffer; \
                             skipped",
                            other.kind()
                        ),
                    );
                    continue;
                }
                Err(BridgeError::UnknownHandle { .. } | BridgeError::StaleHandle { .. }) => {
                    continue;
                }
                Err(error) => return Err(error),
            };
            encoder
                .context
                .transition_buffer(buffer, target)
                .map_err(|source| BridgeError::Command {
                    kind: "dx12AsyncPrepare*",
                    source,
                })?;
        }
        Ok(true)
    }

    fn p33_prepare_texture_views(&mut self, ctx: u64, views: &[i64]) -> Result<bool, BridgeError> {
        let encoder = require_encoder_mut(&mut self.encoders, &self.objects, ctx)?;
        if !encoder.context.is_open() {
            return Err(argument(
                "dx12AsyncPrepareTextureViews requires an open command list (call it after \
                 dx12BeginCommandList)",
            ));
        }
        for handle in views {
            let handle = *handle as u64;
            // A view names its source texture; a raw texture handle is tolerated because the
            // Java helper accepts both.
            let texture_handle = match self.objects.get(handle) {
                Ok(Object::TextureView { texture, .. }) => Some(*texture),
                Ok(Object::Texture(_)) => Some(handle),
                Ok(other) => {
                    redstone_diag::log(
                        Level::Debug,
                        format!(
                            "[dx12-async] prepare: handle 0x{handle:016X} is a {}, not a texture \
                             view; skipped",
                            other.kind()
                        ),
                    );
                    None
                }
                Err(BridgeError::UnknownHandle { .. } | BridgeError::StaleHandle { .. }) => None,
                Err(error) => return Err(error),
            };
            let Some(texture_handle) = texture_handle else {
                continue;
            };
            let texture = state::texture_object(
                &self.objects,
                texture_handle,
                "dx12AsyncPrepareTextureViews",
            )?;
            encoder
                .context
                .transition_texture(texture, redstone_gpu::ResourceUse::ShaderRead)
                .map_err(|source| BridgeError::Command {
                    kind: "dx12AsyncPrepareTextureViews",
                    source,
                })?;
        }
        Ok(true)
    }

    fn p33_current_frame_slot(&self, ctx: u64) -> Result<i32, BridgeError> {
        let encoder = require_encoder(&self.encoders, &self.objects, ctx)?;
        let fence_value = encoder.context.last_submit().value();
        let sections = self
            .session
            .as_ref()
            .map_or(4, |session| session.draw_heap.config().sections);
        if sections == 0 {
            return Ok(0);
        }
        Ok((fence_value % u64::from(sections)) as i32)
    }

    fn p33_current_frame_value(&self, ctx: u64) -> Result<i64, BridgeError> {
        let encoder = require_encoder(&self.encoders, &self.objects, ctx)?;
        Ok(encoder.context.last_submit().value() as i64)
    }

    fn p33_fence_create(&mut self) -> Result<u64, BridgeError> {
        let session = self.session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let manager = AsyncFenceManager::create(&session.device, session.device.queue())
            .map_err(|source| BridgeError::Device { source })?;
        let handle = self.parallel.fences.insert(Arc::new(manager));
        evidence(format!(
            "[dx12-async] fence manager ready: handle=0x{handle:016X} fence=own queue=direct \
             monitor=thread"
        ));
        Ok(handle)
    }

    fn p33_executor_create(&mut self) -> Result<u64, BridgeError> {
        let heap = {
            let session = self.session.as_ref().ok_or(BridgeError::NotInitialized)?;
            let heap = session.draw_heap.raw().clone();
            AsyncExecutor::create(&session.device, &heap)
                .map_err(|source| executor_error("dx12AsyncExecutorCreate", source))?
        };
        let handle = self.parallel.executors.insert(Arc::new(Mutex::new(heap)));
        evidence(format!(
            "[dx12-async] executor ready: handle=0x{handle:016X} framesInFlight={} \
             (allocator+list ring, own fence)",
            redstone_gpu::EXECUTOR_FRAMES_IN_FLIGHT,
        ));
        Ok(handle)
    }

    /// Resolve any resource-backed object to its raw `ID3D12Resource` (executor transitions).
    fn p33_resource_raw(&self, handle: u64) -> Result<ID3D12Resource, BridgeError> {
        match self.objects.get(handle)? {
            Object::Buffer(buffer) => Ok(buffer.raw().clone()),
            Object::Texture(texture) => Ok(texture.raw().clone()),
            Object::TextureView { texture, .. } => {
                let texture_handle = *texture;
                let texture = state::texture_object(
                    &self.objects,
                    texture_handle,
                    "dx12AsyncExecutorAddTransition",
                )?;
                Ok(texture.raw().clone())
            }
            Object::Sampler(_) => Err(BridgeError::WrongKind {
                handle,
                expected: "buffer or texture",
                actual: "sampler",
            }),
        }
    }
}

fn check_len(what: &'static str, actual: usize, needed: usize) -> Result<(), BridgeError> {
    if actual < needed {
        return Err(argument(format!(
            "dx12AsyncBundleRecordPartition: {what} has {actual} entry/entries, needs {needed}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_abi_values_map_to_the_no_timeout_convention() {
        assert_eq!(timeout_millis(-1), 0);
        assert_eq!(timeout_millis(0), 0);
        assert_eq!(timeout_millis(250), 250);
    }

    #[test]
    fn short_partition_arrays_are_typed_errors() {
        assert!(check_len("bBuf", 3, 4).is_err());
        assert!(check_len("bBuf", 4, 4).is_ok());
    }
}
