//! Raw D3D12 timestamp query-heap recording and readback for the JNI query-pool exports.
//!
//! W2 has no query-heap type and no `EndQuery`/`ResolveQueryData` recording API
//! (`renderer/docs/JNI-BRIDGE.md` §7.2), but it does expose the two accessors this module needs:
//! [`Device::raw_device`] for `CreateQueryHeap`/`CreateCommandList` and
//! [`CommandContext`]'s [`ForeignDispatch`] guard for the open list. The guard is the same
//! public raw-list path `surface_raw` uses; it keeps the one-open-list invariant and invalidates
//! the draw-state cache on drop.
//!
//! # Why the read path submits its own list
//!
//! The oracle resolved queries with a serializing one-shot submission
//! (`flushAndWait`, `native/src/dx12_device.cpp:2351-2377`): fresh allocator + list →
//! `ResolveQueryData` into a READBACK buffer → `ExecuteCommandLists` → fence signal + wait →
//! map. Reproducing that here keeps the resolve out of the Java frame's recording and out of
//! W2's frame allocator ring. The one-shot submission signals the **device** fence, and the
//! caller must fold the returned value into [`CommandSync::update_queue_fence`] so Java's
//! `dx12GetFenceValue() + 1` token protocol cannot be satisfied early by this extra signal
//! (the same rule `surface_raw::read_back_buffer` documents).
//!
//! # Tombstone fallback
//!
//! This module is only used when the session exists and a real heap + readback buffer can be
//! created. `Bridge::create_query_pool` falls back to the CPU tombstone when it cannot (no
//! device, `CreateQueryHeap` failure, readback allocation failure), so a timestamp-query pool
//! never returns a null handle (`renderer/docs/JNI-BRIDGE.md` §4.7).
//!
//! # Limitations
//!
//! `dx12GetTimestampNow` stays a tombstone (returns `0`): a real "now" needs an `EndQuery` in a
//! freshly submitted list, which is the same one-shot shape this module's read path already
//! performs. It is deferred to the W2 query-heap API so the frame path does not create a
//! temporary heap per call.

#![allow(unsafe_code)] // D3D12 COM calls; every `unsafe` block below carries a SAFETY note.

use std::collections::HashSet;
use std::time::Duration;

use redstone_diag::{Level, counter, diag};
use redstone_gpu::cmd::{CommandContext, CommandError, CommandSync, ForeignDispatch};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::{Buffer, BufferUsage, Device, GpuError, MapAccess};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
    D3D12_QUERY_TYPE_TIMESTAMP, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12QueryHeap,
};
use windows::core::Interface;

use crate::state::{BRIDGE_BUFFER_STRIDE, BridgeError};

/// How long a query readback waits for its one-shot resolve before giving up.
///
/// The oracle used the same 5 s bound for `flushAndWait` (`dx12_device.cpp:2366-2370`): a stalled
/// queue must produce an error, not an unbounded main-thread hang.
const READBACK_WAIT: Duration = Duration::from_secs(5);

/// Bytes one resolved timestamp writes into the readback buffer (`UINT64`).
const BYTES_PER_TIMESTAMP: u64 = 8;

/// A real D3D12 timestamp query heap plus the READBACK buffer its resolved values land in.
///
/// The heap is created with `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` and `Count = size`; the readback
/// buffer is sized `size * 8` bytes, so a resolve can start at any slot offset.
pub(crate) struct QueryHeap {
    heap: ID3D12QueryHeap,
    readback: Buffer,
    size: u32,
    /// Slots that have an `EndQuery` recorded by this bridge.
    ///
    /// `ResolveQueryData` on a slot that was never performed is debug-layer ERROR 1319
    /// (`Cannot Resolve query that has never been performed for Index [n]`), so a read resolves
    /// only submitted spans. A timer query's normal read (`getValues(rotation * 2, 2)`) is one
    /// two-slot span; a sweep across unwritten slots degrades to per-span resolves instead of
    /// poisoning the validation session. A `HashSet` (not a size-indexed `Vec`) keeps a huge
    /// `dx12CreateQueryPool` request from allocating a proportional bitmap.
    written: HashSet<u32>,
    /// Slots whose writing command list has been submitted.
    ///
    /// A write only makes a query resolvable once the list that recorded it reached
    /// `ExecuteCommandLists`; resolving a written-but-unsubmitted (or abandoned) query is the same
    /// ERROR 1319. A fresh write clears the slot until its own submit marks it, so a slot reused
    /// by the next timer rotation cannot inherit an older submission.
    submitted: HashSet<u32>,
}

impl QueryHeap {
    /// Create the heap and its readback buffer on `device`.
    pub(crate) fn create(device: &Device, size: u32) -> Result<Self, BridgeError> {
        let description = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: size,
            NodeMask: 0,
        };
        let mut heap: Option<ID3D12QueryHeap> = None;
        // SAFETY: the descriptor outlives the call, `heap` is a valid writable out-parameter, and
        // the device is live. `CreateQueryHeap` returns the interface through the typed out-slot.
        unsafe { device.raw_device().CreateQueryHeap(&description, &mut heap) }.map_err(
            |error| BridgeError::Device {
                source: GpuError::hresult("CreateQueryHeap(timestamp)", &error),
            },
        )?;
        let heap = heap.ok_or(BridgeError::Device {
            source: GpuError::DeviceMissing,
        })?;

        let bytes = u64::from(size) * BYTES_PER_TIMESTAMP;
        let buffer_description = BufferDescription::for_buffer(BRIDGE_BUFFER_STRIDE, bytes)
            .map_err(|source| BridgeError::Contract {
                kind: "create query-pool readback",
                source,
            })?;
        let readback = Buffer::create(device, BufferUsage::READBACK, buffer_description).map_err(
            |source| BridgeError::Resource {
                kind: "create query-pool readback",
                source,
            },
        )?;
        Ok(Self {
            heap,
            readback,
            size,
            written: HashSet::new(),
            submitted: HashSet::new(),
        })
    }

    /// One-line identity for the create/read diagnostics.
    pub(crate) fn summary(&self) -> String {
        format!(
            "real heap size={} readback={}B",
            self.size,
            u64::from(self.size) * BYTES_PER_TIMESTAMP
        )
    }

    /// Record `EndQuery(TIMESTAMP)` at `index` into the context's open list.
    ///
    /// The caller validated `index < size`; the `ForeignDispatch` guard is what makes the open
    /// list reachable without a W2 query API. Its `Drop` invalidates the draw-state cache, so a
    /// timestamp write is only free when the next draw re-binds the pipeline (TimerQuery writes at
    /// the frame boundaries; see the module docs).
    pub(crate) fn write(
        &mut self,
        context: &mut CommandContext,
        index: u32,
    ) -> Result<(), BridgeError> {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(BridgeError::Command {
                kind: "writeTimestamp",
                source: CommandError::NoOpenList {
                    op: "writeTimestamp",
                },
            });
        };
        // SAFETY: the list is open (checked by `command_list`), the heap is live and sized
        // `size` timestamp entries, and `index` was validated against that size by the caller.
        // `EndQuery` copies no ownership of the heap.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, index) };
        drop(guard);
        self.written.insert(index);
        self.submitted.remove(&index);
        counter!("native.query_pool.timestamp_written").inc();
        Ok(())
    }

    /// Mark a slot's `EndQuery` as submitted (called by the bridge after `CommandContext::submit`).
    pub(crate) fn mark_submitted(&mut self, index: u32) {
        if self.written.contains(&index) {
            self.submitted.insert(index);
        }
    }

    /// Resolve the submitted slots in `start..start+count`, returning a value-aligned vector with
    /// `0` for slots this bridge never wrote (or whose list was never submitted).
    ///
    /// Assumes the list that recorded those `EndQuery` calls has been submitted (D3D12 executes
    /// the queue in order, so a resolve submitted afterwards observes every prior submission).
    pub(crate) fn read(
        &mut self,
        device: &Device,
        sync: &CommandSync,
        start: u32,
        count: u32,
    ) -> Result<Vec<i64>, BridgeError> {
        let mut values = vec![0i64; count as usize];
        if count == 0 {
            return Ok(values);
        }
        let end = start + count;
        let mut index = start;
        while index < end {
            if !self.submitted.contains(&index) {
                index += 1;
                continue;
            }
            let run_start = index;
            while index < end && self.submitted.contains(&index) {
                index += 1;
            }
            let run_len = index - run_start;
            let resolved = self.resolve(device, sync, run_start, run_len)?;
            let base = (run_start - start) as usize;
            values[base..base + resolved.len()].copy_from_slice(&resolved);
        }
        Ok(values)
    }

    /// One `ResolveQueryData` submission for the contiguous, already-submitted span
    /// `start..start+count`.
    ///
    /// The one-shot submission signals the device fence; `sync` is updated with that value before
    /// returning so Java's `dx12GetFenceValue() + 1` protocol stays ordered.
    fn resolve(
        &mut self,
        device: &Device,
        sync: &CommandSync,
        start: u32,
        count: u32,
    ) -> Result<Vec<i64>, BridgeError> {
        let offset = u64::from(start) * BYTES_PER_TIMESTAMP;
        let bytes = u64::from(count) * BYTES_PER_TIMESTAMP;

        // SAFETY: the device is live and the allocator/list are owned locals that outlive every
        // recorded call below; there is no initial PSO. Same shape as
        // `surface_raw::read_back_buffer`.
        let allocator: ID3D12CommandAllocator = unsafe {
            device
                .raw_device()
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
        }
        .map_err(|error| BridgeError::Device {
            source: GpuError::hresult("CreateCommandAllocator(query readback)", &error),
        })?;
        // SAFETY: as above — `allocator` outlives `list`, and the list starts open.
        let list: ID3D12GraphicsCommandList = unsafe {
            device.raw_device().CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
        }
        .map_err(|error| BridgeError::Device {
            source: GpuError::hresult("CreateCommandList(query readback)", &error),
        })?;

        // SAFETY: the list is open; the heap holds at least `start + count` slots (validated by
        // the caller) and the destination buffer is a live READBACK resource of `size * 8` bytes
        // whose offset is 8-byte aligned (`start * 8`).
        unsafe {
            list.ResolveQueryData(
                &self.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                start,
                count,
                self.readback.raw(),
                offset,
            )
        };
        // SAFETY: the list is open for its first recording; `Close` is required before execute.
        unsafe { list.Close() }.map_err(|error| BridgeError::Device {
            source: GpuError::hresult("Close(query readback)", &error),
        })?;

        let command_list: ID3D12CommandList = list.cast().map_err(|error| BridgeError::Device {
            source: GpuError::hresult("cast query readback command list", &error),
        })?;
        let lists = [Some(command_list)];
        // SAFETY: the list is closed and owned by this function; `ExecuteCommandLists` only
        // enqueues. The signal below is the fence value the wait observes.
        unsafe { device.queue().raw().ExecuteCommandLists(&lists) };
        let value = device
            .fence()
            .signal_next(device.queue())
            .map_err(|source| BridgeError::Device { source })?;
        device
            .fence()
            .wait(value, Some(READBACK_WAIT))
            .map_err(|source| BridgeError::Device { source })?;
        // The resolve signalled the device fence itself; keep the shared counter from lagging
        // the hardware fence (the resource self-test / fence-token rule in `state.rs` §1.1).
        sync.update_queue_fence(value);

        let values = {
            let range = self
                .readback
                .map(MapAccess::Read, offset, bytes)
                .map_err(|source| BridgeError::Resource {
                    kind: "map query-pool readback",
                    source,
                })?;
            range
                .as_slice()
                .chunks_exact(BYTES_PER_TIMESTAMP as usize)
                .map(|chunk| {
                    let mut word = [0u8; BYTES_PER_TIMESTAMP as usize];
                    word.copy_from_slice(chunk);
                    u64::from_le_bytes(word) as i64
                })
                .collect::<Vec<_>>()
        };
        self.readback.unmap();
        counter!("native.query_pool.read").inc();
        diag!(
            Level::Debug,
            "[dx12-native] readQueryValues ok start={start} count={count} fence={value}"
        );
        Ok(values)
    }
}
