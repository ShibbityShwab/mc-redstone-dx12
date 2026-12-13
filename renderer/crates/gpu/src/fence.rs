//! Fence creation, signalling and waiting (W2, oracle unit C5's fence half).
//!
//! The frozen oracle keeps a single process-wide queue fence plus a monotonically increasing
//! `queueFenceValue` (`native/src/dx12_device.cpp:1297-1348, 2836-2926`). Every submit signals
//! the fence with the next value; deferred deletes and `createFence` tokens wait for a value
//! with `SetEventOnCompletion` + `WaitForSingleObject` and report a timeout as
//! `waitFence: TIMEOUT`.
//!
//! This module owns the typed version of that contract:
//!
//! * [`FenceValues`] is a thread-safe monotonic counter; a value is never handed out twice.
//! * [`Fence::signal_next`] advances the counter and signals the queue with it, returning the
//!   value the caller must wait for.
//! * [`Fence::wait`] waits with a bounded timeout and returns [`GpuError::FenceTimeout`] with
//!   both the requested and observed values instead of hanging or panicking.
//! * [`reached`] is the pure comparison used by `get_completed` fast paths.
//!
//! A `Fence` owns the COM object and refcounts it; it does not own the device or the queue.
//! Waiting creates and closes one Win32 event per call, matching the oracle's
//! `waitForQueueFenceValue` (it does not share `gCtx.queueFenceEvent`).
//!
//! The counter is handed out as an `Arc<FenceValues>` so every command context can mirror the
//! device's latest signalled value into its [`CommandSync`](crate::cmd::CommandSync). The
//! oracle's `gCtx.queueFenceValue` was process-wide, so a submission from *any* context (the
//! DXR smoke probe, a pass helper with its own sync, the Java encoder) must be visible to
//! `dx12GetFenceValue`/`dx12WaitForFence`; a per-`CommandSync` counter alone cannot provide
//! that.

#![allow(unsafe_code)] // D3D12/kernel32 calls; every `unsafe` block has a safety comment.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::PCWSTR;

use crate::device::{Device, Queue};
use crate::error::GpuError;

/// Default bounded wait used by `Device::wait_idle` and destructors, matching the oracle's
/// 1 s shutdown grace period (`dx12_device.cpp:1417-1419`).
pub const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_millis(1_000);

/// Whether `completed` has reached `target`.
///
/// Fence values start at 0 and complete in signal order; the comparison is inclusive because
/// signalling value `N` completes exactly `N`.
pub fn reached(completed: u64, target: u64) -> bool {
    completed >= target
}

/// A monotonic fence-value source.
///
/// The C++ oracle used a plain `UINT64 gCtx.queueFenceValue` incremented before each
/// `Signal`; making it an atomic keeps `signal_next` usable from the render thread and any
/// W2 helper without a lock. Values are never reused; a wrap after 2^64 submissions is out of
/// scope for a process lifetime (documented, not silently handled).
#[derive(Debug)]
pub struct FenceValues {
    next: AtomicU64,
}

impl FenceValues {
    /// Start a counter at `initial_value` (0 for a fresh device fence).
    pub fn new(initial_value: u64) -> Self {
        Self {
            next: AtomicU64::new(initial_value),
        }
    }

    /// The latest value that was handed out (0 for a fresh fence).
    pub fn current(&self) -> u64 {
        self.next.load(Ordering::SeqCst)
    }

    /// Hand out the next value.
    pub fn advance(&self) -> u64 {
        self.next.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }
}

/// A D3D12 fence plus the process-local counter that produces its signal values.
#[derive(Debug)]
pub struct Fence {
    raw: ID3D12Fence,
    values: Arc<FenceValues>,
}

impl Fence {
    /// Create a fence on `device` with `initial_value`.
    pub fn create(device: &Device, initial_value: u64) -> Result<Self, GpuError> {
        let raw = device.create_fence_raw(initial_value)?;
        Ok(Self::from_raw(raw, initial_value))
    }

    pub(crate) fn from_raw(raw: ID3D12Fence, initial_value: u64) -> Self {
        Self {
            raw,
            values: Arc::new(FenceValues::new(initial_value)),
        }
    }

    /// The raw fence, for W2 command submission and query code.
    pub fn raw(&self) -> &ID3D12Fence {
        &self.raw
    }

    /// The shared monotonic counter this fence signs with.
    ///
    /// The device owns one counter for its queue fence; a [`CommandSync`](crate::cmd::CommandSync)
    /// that represents the session's queue-fence view attaches the same `Arc`, so a submission
    /// from a context with its own sync still advances the value every JNI fence token reads.
    pub fn values(&self) -> Arc<FenceValues> {
        Arc::clone(&self.values)
    }

    /// The fence's completed value.
    pub fn get_completed(&self) -> u64 {
        // SAFETY: the COM interface is owned by this Fence and live; GetCompletedValue has no
        // pointer arguments and is documented as callable from any thread.
        unsafe { self.raw.GetCompletedValue() }
    }

    /// The latest value handed out by [`Self::signal_next`] (not necessarily completed).
    pub fn next_value(&self) -> u64 {
        self.values.current()
    }

    /// Advance the value and signal it on `queue`, returning the value to wait for.
    ///
    /// The oracle signals `++gCtx.queueFenceValue` immediately after
    /// `ExecuteCommandLists`; callers must invoke this at the same point.
    pub fn signal_next(&self, queue: &Queue) -> Result<u64, GpuError> {
        let value = self.values.advance();
        queue.signal(self, value)?;
        Ok(value)
    }

    /// Wait until the fence reaches `value`.
    ///
    /// `None` means `INFINITE`; a finite timeout produces [`GpuError::FenceTimeout`] with the
    /// requested and observed values. The event is created and closed per call.
    pub fn wait(&self, value: u64, timeout: Option<Duration>) -> Result<(), GpuError> {
        if reached(self.get_completed(), value) {
            return Ok(());
        }

        let timeout_ms = timeout
            .map(|duration| duration.as_millis().min(u32::MAX as u128) as u32)
            .unwrap_or(INFINITE);

        // SAFETY: CreateEventW has no pointer inputs we own (`None` security attributes,
        // `PCWSTR::null()` name) and returns an owned handle that EventHandle closes.
        let event: HANDLE = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|error| GpuError::hresult("CreateEventW", &error))?;
        let event = EventHandle(event);

        // SAFETY: the fence and event handles are live; SetEventOnCompletion only stores the
        // event and does not take ownership of it.
        unsafe { self.raw.SetEventOnCompletion(value, event.0) }
            .map_err(|error| GpuError::hresult("SetEventOnCompletion", &error))?;

        // SAFETY: the event handle is valid until EventHandle::drop at the end of this scope.
        let result = unsafe { WaitForSingleObject(event.0, timeout_ms) };
        if result == WAIT_OBJECT_0 {
            Ok(())
        } else if result == WAIT_TIMEOUT {
            Err(GpuError::FenceTimeout {
                value,
                completed: self.get_completed(),
                timeout_ms,
            })
        } else {
            Err(GpuError::WaitFailed { code: result.0 })
        }
    }

    /// Wait for every value handed out so far (the oracle's `waitForQueueFenceValue` on the
    /// current counter, used by `deviceWaitIdle` and the shutdown path).
    pub fn wait_idle(&self, timeout: Option<Duration>) -> Result<(), GpuError> {
        self.wait(self.next_value(), timeout)
    }
}

/// Owned Win32 event handle; closes exactly once, including on an early `?` return.
#[derive(Debug)]
struct EventHandle(HANDLE);

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is the owned handle returned by CreateEventW and is not closed
            // anywhere else; CloseHandle does not borrow it after the call.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reached_is_inclusive_and_zero_is_immediately_complete() {
        assert!(reached(0, 0));
        assert!(reached(7, 7));
        assert!(reached(8, 7));
        assert!(!reached(6, 7));
    }

    #[test]
    fn fence_values_start_at_the_requested_value_and_advance_monotonically() {
        let values = FenceValues::new(0);
        assert_eq!(values.current(), 0);
        assert_eq!(values.advance(), 1);
        assert_eq!(values.advance(), 2);
        assert_eq!(values.current(), 2);

        let values = FenceValues::new(41);
        assert_eq!(values.advance(), 42);
        assert_eq!(values.current(), 42);
    }
}
