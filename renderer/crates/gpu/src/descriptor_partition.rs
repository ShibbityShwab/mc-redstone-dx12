//! The P33 partitioned descriptor allocator (parallel bundle workers).
//!
//! The frozen oracle's `PartitionedDescriptorAllocator` (`native/src/dx12_async_descriptor.h`,
//! C++ reference tag `cpp-reference-2026-12-13`) splits the session's **one** shader-visible
//! CBV/SRV/UAV draw heap into `(frameSlot, worker)` regions so parallel bundle recorders can
//! write transient CBV/SRV descriptors without racing each other:
//!
//! ```text
//! regionBase(frameSlot, worker)
//!     = frameSlot * frameSlots + syncReserve + worker * slotsPerRegion
//! ```
//!
//! `syncReserve` is the leading part of each frame section the synchronous push ring keeps using
//! (blits, HUD composites, small batches). The rest of the section is divided between workers.
//! Regions are disjoint, so no descriptor write can collide with another worker's, and the
//! section the Java/LOD path selects (`fenceValue % draw-heap sections`) aligns the worker region
//! with the section the main command list is pushing into.
//!
//! [`RegionLayout`] is pure arithmetic and unit-testable without a device; the allocator adds the
//! shared [`DrawHeap`], the atomic cursors and the two writers the bundle path needs:
//!
//! * [`PartitionedDescriptorAllocator::write_cbv`] creates a `D3D12_CONSTANT_BUFFER_VIEW_DESC`
//!   in a region slot (the Java side mostly uses root descriptors for CBVs, but the ABI exposes
//!   the descriptor writer and the record-partition fallback needs it).
//! * [`PartitionedDescriptorAllocator::write_srv`] copies an existing texture-view descriptor.
//!   The copy **must** stage from the view's CPU-readable mirror: `CopyDescriptorsSimple` from a
//!   shader-visible heap is debug-layer ERROR 654 (`renderer/docs/RESOURCES.md` §7), which is why
//!   the source is a [`CpuReadableDescriptor`](crate::heap::CpuReadableDescriptor) minted by the
//!   mirror heap, never the shader-visible handle.
//!
//! The cursors are atomics because the Java worker pool calls the recording exports from several
//! threads. The bridge mutex currently serializes those JNI calls, but the region math and the
//! atomics are the contract; splitting the bridge lock later must not need to revisit this type.

#![allow(unsafe_code)] // D3D12 descriptor-view creation.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CONSTANT_BUFFER_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE,
};

use crate::descriptor::{DescriptorWriter, TextureView};
use crate::device::Device;
use crate::heap::{HeapSlot, PushRingConfig};
use crate::pipeline::DrawHeap;
use crate::resource::Buffer;

/// Frame slots the oracle rotates through (`kAsyncFrameSlots`), also the draw-heap section count.
pub const ASYNC_FRAME_SLOTS: u32 = 4;

/// Maximum workers one pool may split a section into (`kMaxAsyncWorkers`).
pub const MAX_ASYNC_WORKERS: u32 = 8;

/// A rejected partitioned-descriptor operation.
#[derive(Debug, thiserror::Error)]
pub enum PartitionError {
    /// The heap is too small to give every `(frameSlot, worker)` a non-empty region.
    #[error(
        "draw heap of {slots} slot(s) cannot be split into {frame_slots} frame slot(s) x \
         {workers} worker(s) after the {reserved}-slot sync reserve"
    )]
    HeapTooSmall {
        /// Total heap slots.
        slots: u32,
        /// Frame sections requested.
        frame_slots: u32,
        /// Workers per section.
        workers: u32,
        /// Leading sync-ring slots per section.
        reserved: u32,
    },

    /// `workerCount` is outside `1..=MAX_ASYNC_WORKERS`.
    #[error("worker count {workers} is out of range (1..={max})")]
    WorkerCount {
        /// Requested workers.
        workers: u32,
        /// Hard cap.
        max: u32,
    },

    /// A frame slot or worker index is outside the partition.
    #[error(
        "region ({frame_slot}, {worker}) is outside the partition ({frame_slots} slots x \
         {workers} workers)"
    )]
    RegionRange {
        /// Requested frame slot.
        frame_slot: u32,
        /// Requested worker.
        worker: u32,
        /// Partitioned frame slots.
        frame_slots: u32,
        /// Partitioned workers.
        workers: u32,
    },

    /// A request would cross the end of the region.
    #[error(
        "descriptor region ({frame_slot}, {worker}) is exhausted: {used}/{capacity} used, \
         {count} requested"
    )]
    Exhausted {
        /// Frame slot.
        frame_slot: u32,
        /// Worker.
        worker: u32,
        /// Slots already handed out.
        used: u32,
        /// Region capacity.
        capacity: u32,
        /// Slots the request wanted.
        count: u32,
    },

    /// A zero-slot allocation is meaningless and would make the cursor invariant fuzzy.
    #[error("a zero-slot descriptor allocation is not a valid request")]
    ZeroCount,

    /// The heap slot is outside the heap.
    #[error("descriptor slot {slot} is outside the {slots}-slot draw heap")]
    SlotOutOfRange {
        /// Requested slot.
        slot: u32,
        /// Heap size.
        slots: u32,
    },

    /// The constant buffer view would address outside the buffer.
    #[error(
        "CBV range [{offset}, {offset}+{size}) is outside the {buffer_size}-byte buffer (or the \
         256-aligned size crosses its end)"
    )]
    CbvRange {
        /// Byte offset.
        offset: u64,
        /// Requested size.
        size: u64,
        /// Buffer size.
        buffer_size: u64,
    },

    /// A constant buffer view address must be 256-byte aligned (`D3D12_CONSTANT_BUFFER_VIEW_DESC`).
    #[error("CBV offset {offset} is not 256-byte aligned")]
    UnalignedCbv {
        /// Offending offset.
        offset: u64,
    },

    /// The view has no CPU-readable descriptor mirror, so the copy source would be the
    /// shader-visible heap itself (ERROR 654).
    #[error(
        "texture view at heap slot {slot} has no CPU-readable descriptor mirror; create the SRV \
         heap with a mirror (ERROR 654 would otherwise be unavoidable)"
    )]
    MissingCpuMirror {
        /// Destination heap slot.
        slot: u32,
    },

    /// Descriptor copy/write failed in the heap layer.
    #[error(transparent)]
    Descriptor(#[from] crate::descriptor::DescriptorError),
}

/// The pure `(frameSlot, worker)` partition arithmetic.
///
/// The oracle derived `sectionSize = heapSize / kAsyncFrameSlots` and
/// `slotsPerRegion = (sectionSize - reservedPerSection) / workerCount`
/// (`dx12_async_descriptor.cpp:13-31`). The Rust draw heap already carries the partition
/// (`PushRingConfig`), so this type takes it directly and stays device-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionLayout {
    frame_slots: u32,
    workers: u32,
    section_slots: u32,
    reserved: u32,
    usable_per_section: u32,
    slots_per_region: u32,
}

impl RegionLayout {
    /// Derive the worker partition from the draw-heap ring configuration.
    ///
    /// A ring with an explicit `worker_slots` partition uses exactly that many slots per section,
    /// so enabling the parallel path does not move the synchronous ring's capacity. A ring
    /// without one (a test/small heap) uses everything after the sync reserve.
    pub fn from_config(config: PushRingConfig, workers: u32) -> Result<Self, PartitionError> {
        if workers == 0 || workers > MAX_ASYNC_WORKERS {
            return Err(PartitionError::WorkerCount {
                workers,
                max: MAX_ASYNC_WORKERS,
            });
        }
        let frame_slots = config.sections;
        let section_slots = config.frame_slots();
        let reserved = config.sync_slots.min(section_slots);
        let usable_per_section = if config.worker_slots > 0 {
            config
                .worker_slots
                .min(section_slots.saturating_sub(reserved))
        } else {
            section_slots.saturating_sub(reserved)
        };
        let slots_per_region = usable_per_section / workers;
        if frame_slots == 0 || slots_per_region == 0 {
            return Err(PartitionError::HeapTooSmall {
                slots: u32::try_from(config.total_slots()).unwrap_or(u32::MAX),
                frame_slots,
                workers,
                reserved,
            });
        }
        Ok(Self {
            frame_slots,
            workers,
            section_slots,
            reserved,
            usable_per_section,
            slots_per_region,
        })
    }

    /// The shipped 4-section, 8-worker partition (`PushRingConfig::ORACLE`).
    pub fn oracle(workers: u32) -> Result<Self, PartitionError> {
        Self::from_config(PushRingConfig::ORACLE, workers)
    }

    /// Frame sections.
    pub const fn frame_slots(&self) -> u32 {
        self.frame_slots
    }

    /// Workers per section.
    pub const fn workers(&self) -> u32 {
        self.workers
    }

    /// Slots per frame section.
    pub const fn section_slots(&self) -> u32 {
        self.section_slots
    }

    /// Slots at the start of each section kept for the synchronous push ring.
    pub const fn sync_reserve(&self) -> u32 {
        self.reserved
    }

    /// Slots per `(frameSlot, worker)` region.
    pub const fn slots_per_region(&self) -> u32 {
        self.slots_per_region
    }

    /// Slots inside one section the parallel path may use (all worker regions together).
    pub const fn usable_per_section(&self) -> u32 {
        self.usable_per_section
    }

    /// Number of `(frameSlot, worker)` regions.
    pub const fn region_count(&self) -> usize {
        (self.frame_slots * self.workers) as usize
    }

    /// The absolute first slot of `(frame_slot, worker)`.
    pub fn region_base(&self, frame_slot: u32, worker: u32) -> Result<u32, PartitionError> {
        self.check_region(frame_slot, worker)?;
        Ok(self.region_base_unchecked(frame_slot, worker))
    }

    fn check_region(&self, frame_slot: u32, worker: u32) -> Result<(), PartitionError> {
        if frame_slot >= self.frame_slots || worker >= self.workers {
            return Err(PartitionError::RegionRange {
                frame_slot,
                worker,
                frame_slots: self.frame_slots,
                workers: self.workers,
            });
        }
        Ok(())
    }

    fn region_base_unchecked(&self, frame_slot: u32, worker: u32) -> u32 {
        frame_slot * self.section_slots + self.reserved + worker * self.slots_per_region
    }

    fn index(&self, frame_slot: u32, worker: u32) -> usize {
        (frame_slot * self.workers + worker) as usize
    }

    /// Bump-allocate `count` slots from the cursor of `(frame_slot, worker)`.
    ///
    /// Pure over the cursor slice so the CAS/invariants are unit-testable without a device. The
    /// CAS loop makes concurrent reservations safe (the oracle's `compare_exchange_weak`).
    pub fn allocate_with(
        &self,
        cursors: &[AtomicU32],
        frame_slot: u32,
        worker: u32,
        count: u32,
    ) -> Result<u32, PartitionError> {
        self.check_region(frame_slot, worker)?;
        if count == 0 {
            return Err(PartitionError::ZeroCount);
        }
        let cursor = &cursors[self.index(frame_slot, worker)];
        let mut used = cursor.load(Ordering::Acquire);
        loop {
            if used > self.slots_per_region || count > self.slots_per_region - used {
                return Err(PartitionError::Exhausted {
                    frame_slot,
                    worker,
                    used,
                    capacity: self.slots_per_region,
                    count,
                });
            }
            match cursor.compare_exchange_weak(
                used,
                used + count,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(self.region_base_unchecked(frame_slot, worker) + used),
                Err(actual) => used = actual,
            }
        }
    }

    /// Reset every worker cursor of `frame_slot`.
    pub fn reset_with(&self, cursors: &[AtomicU32], frame_slot: u32) -> Result<(), PartitionError> {
        if frame_slot >= self.frame_slots {
            return Err(PartitionError::RegionRange {
                frame_slot,
                worker: 0,
                frame_slots: self.frame_slots,
                workers: self.workers,
            });
        }
        for worker in 0..self.workers {
            cursors[self.index(frame_slot, worker)].store(0, Ordering::Release);
        }
        Ok(())
    }
}

/// The oracle's `PartitionedDescriptorAllocator`: a [`DrawHeap`] plus [`RegionLayout`] cursors.
#[derive(Debug)]
pub struct PartitionedDescriptorAllocator {
    heap: Arc<DrawHeap>,
    layout: RegionLayout,
    slots: u32,
    cursors: Vec<AtomicU32>,
}

impl PartitionedDescriptorAllocator {
    /// Partition `heap` into `(frameSlot, worker)` regions.
    pub fn new(heap: Arc<DrawHeap>, workers: u32) -> Result<Self, PartitionError> {
        let layout = RegionLayout::from_config(heap.config(), workers)?;
        let slots = heap.slots();
        if layout.region_count() == 0 {
            return Err(PartitionError::HeapTooSmall {
                slots,
                frame_slots: layout.frame_slots(),
                workers: layout.workers(),
                reserved: layout.sync_reserve(),
            });
        }
        let mut cursors = Vec::with_capacity(layout.region_count());
        cursors.resize_with(layout.region_count(), || AtomicU32::new(0));
        Ok(Self {
            heap,
            layout,
            slots,
            cursors,
        })
    }

    /// The draw heap this partition belongs to (the parent list must bind the same heap).
    pub const fn heap(&self) -> &Arc<DrawHeap> {
        &self.heap
    }

    /// The pure partition.
    pub const fn layout(&self) -> RegionLayout {
        self.layout
    }

    /// Frame sections (the draw-heap `fenceValue % N` count).
    pub const fn frame_slots(&self) -> u32 {
        self.layout.frame_slots()
    }

    /// Workers per section.
    pub const fn workers(&self) -> u32 {
        self.layout.workers()
    }

    /// Total heap slots.
    pub const fn heap_slots(&self) -> u32 {
        self.slots
    }

    /// Slots at the start of each section kept for the synchronous push ring.
    pub const fn sync_reserve(&self) -> u32 {
        self.layout.sync_reserve()
    }

    /// Slots per `(frameSlot, worker)` region.
    pub const fn slots_per_region(&self) -> u32 {
        self.layout.slots_per_region()
    }

    /// The absolute first slot of `(frame_slot, worker)`.
    pub fn region_base(&self, frame_slot: u32, worker: u32) -> Result<u32, PartitionError> {
        self.layout.region_base(frame_slot, worker)
    }

    /// Atomically reserve `count` contiguous slots inside `(frame_slot, worker)`.
    pub fn allocate(
        &self,
        frame_slot: u32,
        worker: u32,
        count: u32,
    ) -> Result<u32, PartitionError> {
        self.layout
            .allocate_with(&self.cursors, frame_slot, worker, count)
    }

    /// Reset every worker's cursor in one frame section.
    pub fn reset_frame(&self, frame_slot: u32) -> Result<(), PartitionError> {
        self.layout.reset_with(&self.cursors, frame_slot)
    }

    /// CPU handle of an absolute heap slot.
    pub fn cpu_handle(&self, slot: u32) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, PartitionError> {
        self.check_slot(slot)?;
        self.heap
            .descriptor_heap()
            .cpu_handle(HeapSlot::new(slot))
            .map_err(|error| PartitionError::Descriptor(error.into()))
    }

    /// GPU handle of an absolute heap slot (the value a root descriptor table uses).
    pub fn gpu_handle(&self, slot: u32) -> Result<D3D12_GPU_DESCRIPTOR_HANDLE, PartitionError> {
        self.gpu_handle_u64(slot)
            .map(|ptr| D3D12_GPU_DESCRIPTOR_HANDLE { ptr })
    }

    /// GPU handle as the `jlong` the ABI hands Java.
    pub fn gpu_handle_u64(&self, slot: u32) -> Result<u64, PartitionError> {
        self.check_slot(slot)?;
        self.heap
            .descriptor_heap()
            .gpu_handle(HeapSlot::new(slot))
            .map(|handle| handle.ptr)
            .map_err(|error| PartitionError::Descriptor(error.into()))
    }

    fn check_slot(&self, slot: u32) -> Result<(), PartitionError> {
        if slot >= self.slots {
            return Err(PartitionError::SlotOutOfRange {
                slot,
                slots: self.slots,
            });
        }
        Ok(())
    }

    /// Write a constant-buffer view for `buffer[offset, offset+size)` into `slot`.
    ///
    /// Mirrors the oracle's `writeCBV`: the address is `buffer GPU VA + offset`, the size is
    /// rounded up to a 256-byte multiple (D3D12's constant-buffer granularity), and invalid
    /// ranges are typed errors instead of a debug-layer complaint at execution time.
    pub fn write_cbv(
        &self,
        device: &Device,
        slot: u32,
        buffer: &Buffer,
        offset: u64,
        size: u64,
    ) -> Result<(), PartitionError> {
        let destination = self.cpu_handle(slot)?;
        if offset % 256 != 0 {
            return Err(PartitionError::UnalignedCbv { offset });
        }
        let aligned = size
            .checked_add(255)
            .map(|value| value & !255)
            .map(|value| value.max(256))
            .ok_or(PartitionError::CbvRange {
                offset,
                size,
                buffer_size: buffer.size(),
            })?;
        let end = offset
            .checked_add(aligned)
            .ok_or(PartitionError::CbvRange {
                offset,
                size,
                buffer_size: buffer.size(),
            })?;
        // A CBV's `SizeInBytes` is a UINT; a larger aligned span cannot be encoded.
        if size == 0 || aligned > u64::from(u32::MAX) || end > buffer.size() {
            return Err(PartitionError::CbvRange {
                offset,
                size,
                buffer_size: buffer.size(),
            });
        }
        let description = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: buffer.gpu_virtual_address() + offset,
            SizeInBytes: u32::try_from(aligned).unwrap_or(u32::MAX),
        };
        // SAFETY: the buffer is live (borrowed for the call), `description` is fully initialised,
        // and `destination` is a live slot of this shader-visible heap.
        unsafe {
            device
                .raw_device()
                .CreateConstantBufferView(Some(&description), destination)
        };
        Ok(())
    }

    /// Copy an existing texture-view descriptor into `slot`.
    ///
    /// The source is the view's CPU-readable mirror (`TextureView::copy_source`), never the
    /// shader-visible handle: `CopyDescriptorsSimple` may not read a shader-visible heap
    /// (ERROR 654). A view without a mirror is a typed error.
    pub fn write_srv(
        &self,
        device: &Device,
        slot: u32,
        view: &TextureView,
    ) -> Result<(), PartitionError> {
        let _ = self.cpu_handle(slot)?;
        let Some(source) = view.copy_source() else {
            return Err(PartitionError::MissingCpuMirror { slot });
        };
        let writer = DescriptorWriter::new(device, self.heap.descriptor_heap());
        writer.copy_from(HeapSlot::new(slot), source)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursors(layout: RegionLayout) -> Vec<AtomicU32> {
        (0..layout.region_count())
            .map(|_| AtomicU32::new(0))
            .collect()
    }

    #[test]
    fn partition_formula_matches_the_oracle() {
        let layout = RegionLayout::oracle(8).expect("partition");
        assert_eq!(layout.frame_slots(), ASYNC_FRAME_SLOTS);
        assert_eq!(layout.sync_reserve(), 131_072);
        assert_eq!(layout.slots_per_region(), 3_072);
        // section 2, worker 3: 2*155648 + 131072 + 3*3072.
        assert_eq!(
            layout.region_base(2, 3).expect("region"),
            2 * 155_648 + 131_072 + 3 * 3_072
        );
        // The whole section: sync reserve + 8 regions.
        assert_eq!(layout.usable_per_section(), 24_576);
    }

    #[test]
    fn allocation_is_bump_ordered_and_exhaustion_is_typed() {
        let layout = RegionLayout::oracle(8).expect("partition");
        let cursors = cursors(layout);
        let base = layout.region_base(1, 5).expect("region");
        assert_eq!(
            layout.allocate_with(&cursors, 1, 5, 2).expect("first"),
            base
        );
        assert_eq!(
            layout.allocate_with(&cursors, 1, 5, 3).expect("second"),
            base + 2
        );
        // 3072 - 5 = 3067 remaining; ask for one more than that.
        assert!(matches!(
            layout.allocate_with(&cursors, 1, 5, 3_068),
            Err(PartitionError::Exhausted {
                used: 5,
                capacity: 3_072,
                count: 3_068,
                ..
            })
        ));
        assert_eq!(
            layout.allocate_with(&cursors, 1, 5, 3_067).expect("rest"),
            base + 5
        );
        assert!(matches!(
            layout.allocate_with(&cursors, 1, 5, 1),
            Err(PartitionError::Exhausted { .. })
        ));
    }

    #[test]
    fn reset_frame_clears_only_that_section() {
        let layout = RegionLayout::oracle(8).expect("partition");
        let cursors = cursors(layout);
        layout.allocate_with(&cursors, 0, 0, 4).expect("section 0");
        layout.allocate_with(&cursors, 1, 0, 7).expect("section 1");
        layout.reset_with(&cursors, 0).expect("reset");
        let base0 = layout.region_base(0, 0).expect("region 0");
        let base1 = layout.region_base(1, 0).expect("region 1");
        assert_eq!(
            layout.allocate_with(&cursors, 0, 0, 1).expect("reused"),
            base0
        );
        assert_eq!(
            layout
                .allocate_with(&cursors, 1, 0, 1)
                .expect("still advanced"),
            base1 + 7
        );
    }

    #[test]
    fn out_of_range_regions_and_zero_counts_are_rejected() {
        let layout = RegionLayout::oracle(4).expect("partition");
        let cursors = cursors(layout);
        assert!(matches!(
            layout.region_base(4, 0),
            Err(PartitionError::RegionRange { .. })
        ));
        assert!(matches!(
            layout.allocate_with(&cursors, 0, 4, 1),
            Err(PartitionError::RegionRange { .. })
        ));
        assert!(matches!(
            layout.allocate_with(&cursors, 0, 0, 0),
            Err(PartitionError::ZeroCount)
        ));
        assert!(matches!(
            layout.reset_with(&cursors, 4),
            Err(PartitionError::RegionRange { .. })
        ));
    }

    #[test]
    fn workers_are_disjoint_even_at_the_region_edges() {
        let layout = RegionLayout::oracle(8).expect("partition");
        let cursors = cursors(layout);
        let mut previous_end = 0;
        for worker in 0..8 {
            let base = layout.region_base(3, worker).expect("region");
            assert!(base >= previous_end, "regions must not overlap");
            assert_eq!(
                layout
                    .allocate_with(&cursors, 3, worker, 3_072)
                    .expect("full region"),
                base
            );
            assert!(matches!(
                layout.allocate_with(&cursors, 3, worker, 1),
                Err(PartitionError::Exhausted { .. })
            ));
            previous_end = base + 3_072;
        }
    }

    #[test]
    fn worker_count_bounds_and_tiny_heaps_are_typed_errors() {
        assert!(matches!(
            RegionLayout::oracle(0),
            Err(PartitionError::WorkerCount { workers: 0, .. })
        ));
        assert!(matches!(
            RegionLayout::oracle(9),
            Err(PartitionError::WorkerCount { workers: 9, .. })
        ));
        let tiny = PushRingConfig {
            sync_slots: 8,
            worker_slots: 4,
            sections: 4,
        };
        assert!(matches!(
            RegionLayout::from_config(tiny, 8),
            Err(PartitionError::HeapTooSmall { .. })
        ));
    }
}
