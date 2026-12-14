//! The P33 parallel bundle recorder pool.
//!
//! The frozen oracle's `BundleRecorder`/`BundleRecorderPool` (`native/src/dx12_async_bundle.*`)
//! gives every parallel worker its own `D3D12_COMMAND_LIST_TYPE_BUNDLE` allocator + command list.
//! A worker records one draw-dense segment (same pass + PSO + scissor) into a bundle; the parent
//! command list replays it with `ExecuteBundle` in submission order.
//!
//! D3D12 bundles forbid clears, copies, barriers, `OMSetRenderTargets`, viewport/scissor changes
//! and a second `SetDescriptorHeaps`. This type only exposes the permitted subset:
//! `SetPipelineState`/`SetGraphicsRootSignature`, `SetGraphicsRootDescriptorTable`,
//! `IASetVertexBuffers`/`IASetIndexBuffer`/`IASetPrimitiveTopology`, `DrawInstanced`/
//! `DrawIndexedInstanced` and `ExecuteIndirect`. The caller (the Java LOD recorder) has to begin
//! the render pass, bind the attachments and issue the barriers on the parent list, and prepare
//! the buffer states through `dx12AsyncPrepare*`; those are exactly the oracle's rules.
//!
//! # Allocator rotation
//!
//! A command allocator may only be reset after the GPU finished executing the commands recorded
//! from it. The oracle rotates `kBundleFrameSlots = 4` frame sections × `kBundleBatchesPerFrame =
//! 16` batches inside a frame:
//!
//! * the frame slot is `fenceValue % 4`, the same section the draw heap and the parent list use;
//! * the batch number increments within one frame, because several `drawMultipleIndexed` batches
//!   of one frame have already been `ExecuteBundle`d and cannot share a reset allocator until the
//!   parent list completes;
//! * the 17th batch in one frame is a typed rejection: the caller falls back to serial recording
//!   for that segment (correct, just not parallel).
//!
//! Bundles recorded here bind the parent's shader-visible draw heap once at [`BundleRecorder::begin`]
//! because a bundle does not inherit the parent's descriptor heaps, and the recorder's
//! `SetGraphicsRootDescriptorTable` handles must resolve against the same heap the parent binds
//! when it replays the bundle (the oracle's crash without that `SetDescriptorHeaps`).

#![allow(unsafe_code)] // D3D12 bundle recording.

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_BUNDLE, D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_INDEX_BUFFER_VIEW,
    D3D12_VERTEX_BUFFER_VIEW, ID3D12CommandAllocator, ID3D12CommandSignature, ID3D12DescriptorHeap,
    ID3D12Device, ID3D12GraphicsCommandList, ID3D12PipelineState,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};

use crate::device::Device;
use crate::pipeline::GraphicsPipeline;
use crate::resource::Buffer;

/// Frame sections a bundle allocator rotates through (`kBundleFrameSlots`).
pub const BUNDLE_FRAME_SLOTS: u32 = 4;

/// Batches one frame may record (`kBundleBatchesPerFrame`).
pub const BUNDLE_BATCHES_PER_FRAME: u32 = 16;

/// `(allocator, list)` pairs one worker owns (`kBundleSlotCount`).
pub const BUNDLE_SLOTS_PER_WORKER: u32 = BUNDLE_FRAME_SLOTS * BUNDLE_BATCHES_PER_FRAME;

/// `D3D12_DRAW_INDEXED_ARGUMENTS` byte stride (the device's indexed command signature).
pub const DRAW_INDEXED_ARGUMENT_STRIDE: u64 = 20;

/// A rejected bundle operation.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// The worker index is outside the pool.
    #[error("bundle worker {worker} is outside the {workers}-worker pool")]
    WorkerOutOfRange {
        /// Requested worker.
        worker: u32,
        /// Pool size.
        workers: u32,
    },

    /// A zero-worker pool cannot record.
    #[error("a bundle recorder pool needs at least one worker")]
    NoWorkers,

    /// The recorder is already inside `begin`/`end`.
    #[error("bundle worker {worker} is already recording")]
    AlreadyRecording {
        /// Worker.
        worker: u32,
    },

    /// No `begin` was issued.
    #[error("bundle worker {worker} is not recording")]
    NotRecording {
        /// Worker.
        worker: u32,
    },

    /// This frame already used all 16 allocator batches of its frame slot.
    #[error(
        "bundle frame {frame_value} (slot {frame_slot}) already used its \
         {BUNDLE_BATCHES_PER_FRAME} allocator batches; fall back to serial recording"
    )]
    QuotaExhausted {
        /// Frame section.
        frame_slot: u32,
        /// Raw frame value.
        frame_value: u64,
    },

    /// `CreateCommandAllocator`/`CreateCommandList` failed.
    #[error("create bundle command objects: {source}")]
    Create {
        /// Underlying device error.
        #[source]
        source: crate::error::GpuError,
    },

    /// `Reset`/`Close` failed.
    #[error("{context} failed: {source}")]
    Command {
        /// Call site.
        context: &'static str,
        /// Underlying device error.
        #[source]
        source: crate::error::GpuError,
    },

    /// A draw range is invalid.
    #[error(
        "{what} range is out of bounds: first={first}, count={count}, available={available} \
         (offset {offset})"
    )]
    Range {
        /// What was addressed.
        what: &'static str,
        /// First element/byte.
        first: u64,
        /// Count.
        count: u64,
        /// Available elements/bytes.
        available: u64,
        /// Byte offset for indirect arguments.
        offset: u64,
    },

    /// The indirect argument offset is not 4-byte aligned (`ExecuteIndirect` requirement).
    #[error("indirect argument offset {offset} is not 4-byte aligned")]
    UnalignedIndirect {
        /// Offending offset.
        offset: u64,
    },

    /// A zero-stride vertex buffer view is invalid unless the bound pipeline corrects it.
    #[error("vertex buffer slot {slot} has a zero stride and the bound pipeline has no correction")]
    ZeroStride {
        /// Vertex buffer slot.
        slot: u32,
    },
}

/// Counters one recorder reports (the oracle's `BundleRecorder::Stats`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BundleStats {
    /// Recorded commands.
    pub commands_recorded: u64,
    /// Draw calls.
    pub draw_calls: u64,
    /// Indexed elements.
    pub index_count: u64,
    /// Non-indexed vertices.
    pub vertex_count: u64,
    /// Descriptor-table updates.
    pub descriptor_updates: u64,
}

/// One worker's bundle recorder: 64 `(allocator, bundle list)` pairs.
pub struct BundleRecorder {
    device: ID3D12Device,
    allocators: Vec<ID3D12CommandAllocator>,
    lists: Vec<ID3D12GraphicsCommandList>,
    heap: ID3D12DescriptorHeap,
    indexed_signature: ID3D12CommandSignature,
    worker: u32,
    recording: bool,
    active_slot: u32,
    frame_of_slot: [u64; BUNDLE_FRAME_SLOTS as usize],
    batch_of_slot: [u32; BUNDLE_FRAME_SLOTS as usize],
    pipeline: Option<Arc<GraphicsPipeline>>,
    stats: BundleStats,
}

// SAFETY: the recorder's COM interfaces are used only while the owning pool holds its
// `Mutex<BundleRecorder>`; D3D12 command lists/allocators are free-threaded for recording when
// accessed exclusively. The pool serializes each worker.
unsafe impl Send for BundleRecorder {}
unsafe impl Sync for BundleRecorder {}

impl BundleRecorder {
    /// Create the 64 allocator/list pairs for `worker`.
    pub fn create(
        device: &Device,
        heap: &ID3D12DescriptorHeap,
        worker: u32,
    ) -> Result<Self, BundleError> {
        let raw_device = device.raw_device().clone();
        let mut allocators = Vec::with_capacity(BUNDLE_SLOTS_PER_WORKER as usize);
        let mut lists = Vec::with_capacity(BUNDLE_SLOTS_PER_WORKER as usize);
        for _ in 0..BUNDLE_SLOTS_PER_WORKER {
            // SAFETY: plain device calls with default node mask; every out parameter is checked
            // by the `?` below.
            let allocator = unsafe {
                raw_device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_BUNDLE)
                    .map_err(|error| BundleError::Create {
                        source: crate::error::GpuError::hresult("CreateCommandAllocator", &error),
                    })?
            };
            // SAFETY: the allocator is live and initial state `None` is a valid closed list.
            let list: ID3D12GraphicsCommandList = unsafe {
                raw_device
                    .CreateCommandList(
                        0,
                        D3D12_COMMAND_LIST_TYPE_BUNDLE,
                        &allocator,
                        None::<&ID3D12PipelineState>,
                    )
                    .map_err(|error| BundleError::Create {
                        source: crate::error::GpuError::hresult("CreateCommandList", &error),
                    })?
            };
            // The D3D12 constructor leaves the list open; close it so `begin` can reset it.
            // SAFETY: the list is live and was just created.
            unsafe { list.Close() }.map_err(|error| BundleError::Command {
                context: "bundle list initial Close",
                source: crate::error::GpuError::hresult("ID3D12GraphicsCommandList::Close", &error),
            })?;
            allocators.push(allocator);
            lists.push(list);
        }
        Ok(Self {
            device: raw_device,
            allocators,
            lists,
            heap: heap.clone(),
            indexed_signature: device.command_signatures().indexed().clone(),
            worker,
            recording: false,
            active_slot: 0,
            // `u64::MAX` = never used (fence values start at 1), the oracle's sentinel.
            frame_of_slot: [u64::MAX; BUNDLE_FRAME_SLOTS as usize],
            batch_of_slot: [0; BUNDLE_FRAME_SLOTS as usize],
            pipeline: None,
            stats: BundleStats::default(),
        })
    }

    /// The worker id.
    pub const fn worker(&self) -> u32 {
        self.worker
    }

    /// Whether a bundle is open.
    pub const fn is_recording(&self) -> bool {
        self.recording
    }

    /// Counters from the current/last bundle.
    pub const fn stats(&self) -> BundleStats {
        self.stats
    }

    fn list(&self) -> Result<&ID3D12GraphicsCommandList, BundleError> {
        if !self.recording {
            return Err(BundleError::NotRecording {
                worker: self.worker,
            });
        }
        self.lists
            .get(self.active_slot as usize)
            .ok_or(BundleError::NotRecording {
                worker: self.worker,
            })
    }

    /// The bound pipeline's corrected stride for `slot`, matching the synchronous draw path.
    pub fn corrected_stride(&self, slot: u32) -> Option<u32> {
        self.pipeline
            .as_ref()
            .and_then(|pipeline| pipeline.vertex_stride(slot))
    }

    /// Begin a bundle for `(frame_slot, frame_value)`.
    pub fn begin(&mut self, frame_slot: u32, frame_value: u64) -> Result<(), BundleError> {
        if self.recording {
            return Err(BundleError::AlreadyRecording {
                worker: self.worker,
            });
        }
        let frame_slot = frame_slot % BUNDLE_FRAME_SLOTS;
        if self.frame_of_slot[frame_slot as usize] != frame_value {
            self.frame_of_slot[frame_slot as usize] = frame_value;
            self.batch_of_slot[frame_slot as usize] = 0;
        }
        let batch = self.batch_of_slot[frame_slot as usize];
        if batch >= BUNDLE_BATCHES_PER_FRAME {
            return Err(BundleError::QuotaExhausted {
                frame_slot,
                frame_value,
            });
        }
        self.batch_of_slot[frame_slot as usize] = batch + 1;
        let slot = frame_slot * BUNDLE_BATCHES_PER_FRAME + batch;
        let Some(allocator) = self.allocators.get(slot as usize) else {
            return Err(BundleError::QuotaExhausted {
                frame_slot,
                frame_value,
            });
        };
        let Some(list) = self.lists.get(slot as usize) else {
            return Err(BundleError::QuotaExhausted {
                frame_slot,
                frame_value,
            });
        };
        // SAFETY: the allocator is not referenced by any recording list (the slot rotation above
        // guarantees the GPU completed the earlier submission); `list` was closed in `create` or
        // by `end`.
        unsafe { allocator.Reset() }.map_err(|error| BundleError::Command {
            context: "ID3D12CommandAllocator::Reset (bundle)",
            source: crate::error::GpuError::hresult("ID3D12CommandAllocator::Reset", &error),
        })?;
        // SAFETY: the allocator and list are live, no other list references this allocator, and
        // the reset leaves the bundle in the recording state.
        unsafe { list.Reset(allocator, None::<&ID3D12PipelineState>) }.map_err(|error| {
            BundleError::Command {
                context: "ID3D12GraphicsCommandList::Reset (bundle)",
                source: crate::error::GpuError::hresult("ID3D12GraphicsCommandList::Reset", &error),
            }
        })?;
        // A bundle does not inherit the parent's descriptor heaps; `SetGraphicsRootDescriptorTable`
        // inside it resolves GPU handles against whatever heap this list has bound. The parent
        // must bind the same heap (the session's draw heap) when it executes the bundle.
        // SAFETY: the heap is live for the recorder's lifetime; one call per bundle is allowed.
        unsafe { list.SetDescriptorHeaps(&[Some(self.heap.clone())]) };
        self.recording = true;
        self.active_slot = slot;
        self.pipeline = None;
        self.stats = BundleStats::default();
        Ok(())
    }

    /// Close the bundle and return the recorded command list.
    pub fn end(&mut self) -> Result<ID3D12GraphicsCommandList, BundleError> {
        let list = self.list()?.clone();
        self.recording = false;
        // SAFETY: the list is open (checked by `list()`) and belongs to this recorder.
        unsafe { list.Close() }.map_err(|error| BundleError::Command {
            context: "ID3D12GraphicsCommandList::Close (bundle)",
            source: crate::error::GpuError::hresult("ID3D12GraphicsCommandList::Close", &error),
        })?;
        Ok(list)
    }

    /// Bind a pipeline's root signature, PSO and primitive topology, and remember its corrected
    /// vertex strides.
    pub fn set_pipeline_state(
        &mut self,
        pipeline: &Arc<GraphicsPipeline>,
        has_depth: bool,
    ) -> Result<(), BundleError> {
        let list = self.list()?.clone();
        let pso = pipeline.pso(has_depth);
        // SAFETY: the list is open, the pipeline owns the root signature/PSO and keeps them
        // alive, and the topology is a plain enum copy.
        unsafe {
            list.SetGraphicsRootSignature(pipeline.root().raw());
            list.SetPipelineState(pso);
            list.IASetPrimitiveTopology(pipeline.description().topology().d3d12());
        }
        self.pipeline = Some(Arc::clone(pipeline));
        self.stats.commands_recorded += 3;
        Ok(())
    }

    /// Bind a root descriptor table by GPU handle.
    pub fn set_descriptor_table(&mut self, slot: u32, gpu_handle: u64) -> Result<(), BundleError> {
        let list = self.list()?.clone();
        // SAFETY: the list is open; the handle comes from the draw heap the caller will bind.
        unsafe {
            list.SetGraphicsRootDescriptorTable(
                slot,
                D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_handle },
            )
        };
        self.stats.commands_recorded += 1;
        self.stats.descriptor_updates += 1;
        Ok(())
    }

    /// Bind a constant buffer through a root descriptor (the P64 CBV path).
    ///
    /// The GPU virtual address is baked into the command list, so this costs no descriptor-heap
    /// slot. The oracle's P57/P64 partition recorder uses it for every `bType == 0` binding.
    pub fn set_root_constant_buffer_view(
        &mut self,
        root_index: u32,
        address: u64,
    ) -> Result<(), BundleError> {
        let list = self.list()?.clone();
        // SAFETY: the list is open; the address belongs to a live buffer the caller keeps alive.
        unsafe { list.SetGraphicsRootConstantBufferView(root_index, address) };
        self.stats.commands_recorded += 1;
        Ok(())
    }

    /// Bind one vertex buffer view.
    pub fn set_vertex_buffer(
        &mut self,
        slot: u32,
        buffer: &Buffer,
        offset: u64,
        stride: u32,
    ) -> Result<(), BundleError> {
        let size = buffer.size();
        if offset >= size {
            return Err(BundleError::Range {
                what: "vertex buffer",
                first: offset,
                count: 1,
                available: size,
                offset,
            });
        }
        let effective = self.corrected_stride(slot).unwrap_or(stride);
        if effective == 0 {
            return Err(BundleError::ZeroStride { slot });
        }
        let view = D3D12_VERTEX_BUFFER_VIEW {
            BufferLocation: buffer.gpu_virtual_address() + offset,
            SizeInBytes: u32::try_from(size - offset).unwrap_or(u32::MAX),
            StrideInBytes: effective,
        };
        let list = self.list()?.clone();
        // SAFETY: the list is open; the view addresses a live subrange of the buffer.
        unsafe { list.IASetVertexBuffers(slot, Some(&[view])) };
        self.stats.commands_recorded += 1;
        Ok(())
    }

    /// Bind the index buffer (`index_type`: 0 = `R16_UINT`, 1 = `R32_UINT`).
    pub fn set_index_buffer(
        &mut self,
        buffer: &Buffer,
        index_type: i32,
    ) -> Result<(), BundleError> {
        let view = D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: buffer.gpu_virtual_address(),
            SizeInBytes: u32::try_from(buffer.size()).unwrap_or(u32::MAX),
            Format: if index_type == 1 {
                DXGI_FORMAT_R32_UINT
            } else {
                DXGI_FORMAT_R16_UINT
            },
        };
        let list = self.list()?.clone();
        // SAFETY: the list is open; the view covers the whole live buffer.
        unsafe { list.IASetIndexBuffer(Some(&view)) };
        self.stats.commands_recorded += 1;
        Ok(())
    }

    /// `DrawIndexedInstanced`; a zero index count is a successful no-op.
    pub fn draw_indexed(
        &mut self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    ) -> Result<(), BundleError> {
        if index_count == 0 {
            return Ok(());
        }
        let list = self.list()?.clone();
        // SAFETY: the list is open inside the parent's render pass (the caller's contract).
        unsafe {
            list.DrawIndexedInstanced(
                index_count,
                instance_count,
                first_index,
                base_vertex,
                first_instance,
            )
        };
        self.stats.draw_calls += 1;
        self.stats.index_count += u64::from(index_count);
        Ok(())
    }

    /// `DrawInstanced`; a zero vertex count is a successful no-op.
    pub fn draw(
        &mut self,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    ) -> Result<(), BundleError> {
        if vertex_count == 0 {
            return Ok(());
        }
        let list = self.list()?.clone();
        // SAFETY: the list is open inside the parent's render pass.
        unsafe { list.DrawInstanced(vertex_count, instance_count, first_vertex, first_instance) };
        self.stats.draw_calls += 1;
        self.stats.vertex_count += u64::from(vertex_count);
        Ok(())
    }

    /// `ExecuteIndirect(DRAW_INDEXED)` into the bundle.
    pub fn draw_indexed_indirect(
        &mut self,
        commands: &Buffer,
        offset: u64,
        draw_count: u32,
    ) -> Result<(), BundleError> {
        if draw_count == 0 {
            return Ok(());
        }
        if offset % 4 != 0 {
            return Err(BundleError::UnalignedIndirect { offset });
        }
        let bytes = u64::from(draw_count)
            .checked_mul(DRAW_INDEXED_ARGUMENT_STRIDE)
            .ok_or(BundleError::Range {
                what: "indirect draw arguments",
                first: offset,
                count: u64::from(draw_count),
                available: commands.size(),
                offset,
            })?;
        let end = offset.checked_add(bytes).ok_or(BundleError::Range {
            what: "indirect draw arguments",
            first: offset,
            count: u64::from(draw_count),
            available: commands.size(),
            offset,
        })?;
        if end > commands.size() {
            return Err(BundleError::Range {
                what: "indirect draw arguments",
                first: offset,
                count: bytes,
                available: commands.size(),
                offset,
            });
        }
        let list = self.list()?.clone();
        // SAFETY: the list is open, the argument range was checked, and `commands` is live for
        // the call. D3D12 forbids a null command signature; this one belongs to the device.
        unsafe {
            list.ExecuteIndirect(
                &self.indexed_signature,
                draw_count,
                commands.raw(),
                offset,
                None::<&windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
                0,
            )
        };
        self.stats.draw_calls += u64::from(draw_count);
        Ok(())
    }
}

/// The bundle recorder pool: one [`BundleRecorder`] per worker, each behind its own lock.
pub struct BundlePool {
    workers: u32,
    recorders: Vec<Mutex<BundleRecorder>>,
}

impl BundlePool {
    /// Create `workers` recorders that bind `heap` inside every bundle.
    pub fn create(
        device: &Device,
        heap: &ID3D12DescriptorHeap,
        workers: u32,
    ) -> Result<Self, BundleError> {
        if workers == 0 {
            return Err(BundleError::NoWorkers);
        }
        let mut recorders = Vec::with_capacity(workers as usize);
        for worker in 0..workers {
            recorders.push(Mutex::new(BundleRecorder::create(device, heap, worker)?));
        }
        Ok(Self { workers, recorders })
    }

    /// Workers in the pool.
    pub const fn worker_count(&self) -> u32 {
        self.workers
    }

    /// Run `f` on one worker's recorder. The per-worker lock is the only lock a recording call
    /// takes (no bridge lock is held here by construction; the caller passes the resolved pool).
    pub fn with_recorder<T>(
        &self,
        worker: u32,
        f: impl FnOnce(&mut BundleRecorder) -> T,
    ) -> Result<T, BundleError> {
        let slot = self
            .recorders
            .get(worker as usize)
            .ok_or(BundleError::WorkerOutOfRange {
                worker,
                workers: self.workers,
            })?;
        match slot.lock() {
            Ok(mut recorder) => Ok(f(&mut recorder)),
            Err(poisoned) => {
                // A panicking caller leaves the recorder's D3D12 objects allocated; recovering
                // the guard keeps teardown (`BundlePool::drop`) able to release them. Any partial
                // bundle is the caller's to discard (it never reached `ExecuteBundle`).
                let mut recorder = poisoned.into_inner();
                Ok(f(&mut recorder))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The batch/slot bookkeeping is pure and is what protects allocator reuse; exercise it
    /// through the same arrays a recorder uses.
    #[test]
    fn frame_batches_rotate_and_quota_is_16_per_frame() {
        let mut frame_of_slot = [u64::MAX; BUNDLE_FRAME_SLOTS as usize];
        let mut batch_of_slot = [0; BUNDLE_FRAME_SLOTS as usize];
        let mut assign = |frame_slot: u32, frame_value: u64| -> Option<u32> {
            let fs = (frame_slot % BUNDLE_FRAME_SLOTS) as usize;
            if frame_of_slot[fs] != frame_value {
                frame_of_slot[fs] = frame_value;
                batch_of_slot[fs] = 0;
            }
            let batch = batch_of_slot[fs];
            if batch >= BUNDLE_BATCHES_PER_FRAME {
                return None;
            }
            batch_of_slot[fs] = batch + 1;
            Some(frame_slot % BUNDLE_FRAME_SLOTS * BUNDLE_BATCHES_PER_FRAME + batch)
        };
        // 16 distinct allocator slots in frame 7 of section 2.
        let mut seen = Vec::new();
        for _ in 0..BUNDLE_BATCHES_PER_FRAME {
            seen.push(assign(2, 7).expect("batch"));
        }
        assert_eq!(seen[0], 2 * BUNDLE_BATCHES_PER_FRAME);
        assert_eq!(seen[15], 2 * BUNDLE_BATCHES_PER_FRAME + 15);
        assert_eq!(assign(2, 7), None, "the 17th batch in one frame must fail");
        // A new frame resets the batch counter: batch 0 of slot 2 again.
        assert_eq!(assign(2, 8), Some(2 * BUNDLE_BATCHES_PER_FRAME));
        // A different section has its own counter.
        assert_eq!(assign(3, 8), Some(3 * BUNDLE_BATCHES_PER_FRAME));
        // Section selection is modulo 4 (fenceValue % 4), like the draw heap.
        assert_eq!(
            assign(6, 9),
            Some(2 * BUNDLE_BATCHES_PER_FRAME),
            "frame slot 6 is section 2"
        );
    }

    #[test]
    fn slot_count_matches_the_oracle_constants() {
        assert_eq!(BUNDLE_FRAME_SLOTS, 4);
        assert_eq!(BUNDLE_BATCHES_PER_FRAME, 16);
        assert_eq!(BUNDLE_SLOTS_PER_WORKER, 64);
        assert_eq!(DRAW_INDEXED_ARGUMENT_STRIDE, 20);
    }
}
