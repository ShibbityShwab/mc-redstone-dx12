//! The P33 fence manager: an `ID3D12Fence` plus a non-polling monitor thread.
//!
//! The frozen oracle's `AsyncFenceManager` (`native/src/dx12_async_fence.{h,cpp}`) replaced the
//! Java side's 1 ms polling with `ID3D12Fence::SetEventOnCompletion` and a dedicated wait thread:
//!
//! * [`AsyncFenceManager::register_callback`] records a completion callback for a fence value;
//! * the monitor thread waits for the *earliest* pending value with `SetEventOnCompletion` plus a
//!   manual-reset wake event (no polling loop on the fence), and invokes every completed callback
//!   **outside** its own lock so a callback may register/unregister again;
//! * [`AsyncFenceManager::wait`] is the blocking `SetEventOnCompletion` + `WaitForSingleObject`
//!   path (`timeout == 0` means infinite, the ABI's convention);
//! * [`AsyncFenceManager::signal`] is the `queue->Signal(fence, value)` convenience wrapper;
//! * [`AsyncFenceManager::shutdown`] stops the monitor and drains unfinished callbacks with
//!   `success = false`.
//!
//! The Java contract is [`Dx12FenceCallback`] `(long fenceValue, boolean success)`; the native
//! side supplies that as an opaque [`FenceCallback`] closure so this module has no JNI dependency
//! and is unit-testable off the render thread.

#![allow(unsafe_code)] // Win32 events and D3D12 fence calls.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::device::{Device, Queue};
use crate::error::GpuError;
use crate::fence::Fence;

/// A completion callback. Called on the monitor thread (or the registering thread when the value
/// is already complete / the manager is stopped), never while the manager holds its lock.
pub type FenceCallback = Box<dyn FnMut(u64, bool) + Send + 'static>;

/// One observed callback outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackOutcome {
    /// The fence reached the value: `success = true`.
    Completed,
    /// The registration's timeout elapsed before the fence reached the value.
    TimedOut,
    /// The manager stopped before either happened.
    Cancelled,
}

impl CallbackOutcome {
    /// The `success` flag the Java callback receives.
    pub const fn success(self) -> bool {
        matches!(self, Self::Completed)
    }
}

/// Decide what a pending registration should do, given the fence's completed value.
///
/// `elapsed_ms` is `None` for a registration that is only checked at completion (a callback with
/// `timeout_ms == 0`, the oracle's "no timeout").
pub fn callback_outcome(
    completed: u64,
    target: u64,
    elapsed_ms: Option<u64>,
    timeout_ms: u64,
) -> Option<CallbackOutcome> {
    if completed >= target {
        return Some(CallbackOutcome::Completed);
    }
    match (elapsed_ms, timeout_ms) {
        (Some(elapsed), timeout) if timeout > 0 && elapsed >= timeout => {
            Some(CallbackOutcome::TimedOut)
        }
        _ => None,
    }
}

/// Aggregate callback statistics (the oracle's `AsyncFenceManager::Stats`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FenceManagerStats {
    /// Callbacks registered.
    pub total_callbacks: u64,
    /// Callbacks still waiting for the fence.
    pub pending_callbacks: u64,
    /// Callbacks that saw the fence complete.
    pub completed_callbacks: u64,
    /// Callbacks whose timeout elapsed first.
    pub timed_out_callbacks: u64,
    /// Running average of the observed wait, microseconds (the oracle's decayed average).
    pub avg_wait_us: u64,
}

struct PendingCallback {
    callback: FenceCallback,
    timeout_ms: u64,
    started: Instant,
}

struct StatsAccumulator {
    total: u64,
    completed: u64,
    timed_out: u64,
    avg_wait_us: u64,
}

impl StatsAccumulator {
    fn observe(&mut self, outcome: CallbackOutcome, waited: Duration) {
        match outcome {
            CallbackOutcome::Completed => self.completed += 1,
            CallbackOutcome::TimedOut => self.timed_out += 1,
            CallbackOutcome::Cancelled => {}
        }
        let waited_us = waited.as_micros().min(u128::from(u64::MAX)) as u64;
        self.avg_wait_us = (self.avg_wait_us + waited_us) / 2;
    }
}

/// The owned Win32 wake event; closes exactly once.
struct WakeEvent(usize);

impl WakeEvent {
    fn create() -> Result<Self, GpuError> {
        // SAFETY: CreateEventW has no pointer inputs we own (`None` security attributes, null
        // name); manual reset so a registration cannot be lost between checks.
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|error| GpuError::hresult("CreateEventW (fence manager)", &error))?;
        Ok(Self(handle.0 as usize))
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.0 as *mut _)
    }

    fn set(&self) {
        if self.0 != 0 {
            // SAFETY: `self.0` is the owned event handle; SetEvent does not close it.
            let _ = unsafe { SetEvent(self.raw()) };
        }
    }

    fn reset(&self) {
        if self.0 != 0 {
            // SAFETY: as above; ResetEvent does not close the handle.
            let _ = unsafe { ResetEvent(self.raw()) };
        }
    }
}

impl Drop for WakeEvent {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: the handle is owned by this value and closed exactly once.
            let _ = unsafe { CloseHandle(self.raw()) };
            self.0 = 0;
        }
    }
}

/// The state shared by the manager and its monitor thread.
struct FenceControl {
    fence: ID3D12Fence,
    running: AtomicBool,
    pending: Mutex<HashMap<u64, PendingCallback>>,
    stats: Mutex<StatsAccumulator>,
    /// Raw copy of the manager's wake handle (the manager owns its lifetime).
    wake: usize,
}

impl FenceControl {
    fn wake_handle(&self) -> HANDLE {
        HANDLE(self.wake as *mut _)
    }

    fn wake(&self) {
        if self.wake != 0 {
            // SAFETY: the wake handle is owned by the manager, which outlives `shutdown` (the
            // thread is joined before the handle closes).
            let _ = unsafe { SetEvent(self.wake_handle()) };
        }
    }

    fn completed(&self) -> u64 {
        // SAFETY: the fence is live for the manager/thread lifetime; GetCompletedValue has no
        // pointer arguments and is callable from any thread.
        unsafe { self.fence.GetCompletedValue() }
    }

    fn is_complete(&self, value: u64) -> bool {
        self.completed() >= value
    }

    /// Invoke every callback whose fence value completed or timed out. Callbacks run outside the
    /// lock, so a callback may register/unregister again.
    fn process(&self) {
        let completed = self.completed();
        let now = Instant::now();
        let mut ready: Vec<(u64, PendingCallback, CallbackOutcome)> = Vec::new();
        {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let values: Vec<u64> = pending.keys().copied().collect();
            for value in values {
                let elapsed = pending
                    .get(&value)
                    .map(|entry| now.saturating_duration_since(entry.started))
                    .unwrap_or_default();
                let timeout_ms = pending.get(&value).map_or(0, |entry| entry.timeout_ms);
                let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                let outcome = callback_outcome(completed, value, Some(elapsed_ms), timeout_ms);
                if let Some(outcome) = outcome {
                    if let Some(entry) = pending.remove(&value) {
                        ready.push((value, entry, outcome));
                    }
                }
            }
        }
        if ready.is_empty() {
            return;
        }
        {
            let mut stats = self
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (_, entry, outcome) in &ready {
                stats.observe(*outcome, entry.started.elapsed());
            }
        }
        for (value, mut entry, outcome) in ready {
            (entry.callback)(value, outcome.success());
        }
    }

    /// Drain everything still pending (shutdown path).
    fn drain(&self) -> Vec<(u64, PendingCallback)> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.drain().collect()
    }
}

/// The P33 fence manager.
pub struct AsyncFenceManager {
    fence: Fence,
    queue: Queue,
    wake: WakeEvent,
    control: Arc<FenceControl>,
    monitor: Option<JoinHandle<()>>,
}

// SAFETY: every mutable field is behind a `Mutex`; the fence/queue are free-threaded D3D12
// interfaces, and the wake event is only signalled/waited on, never moved.
unsafe impl Send for AsyncFenceManager {}
unsafe impl Sync for AsyncFenceManager {}

impl AsyncFenceManager {
    /// Create the fence and start the monitor thread.
    pub fn create(device: &Device, queue: &Queue) -> Result<Self, GpuError> {
        let fence = device.create_fence(0)?;
        let queue = Queue::from_raw(queue.raw().clone(), queue.timestamp_frequency());
        let wake = WakeEvent::create()?;
        let control = Arc::new(FenceControl {
            fence: fence.raw().clone(),
            running: AtomicBool::new(true),
            pending: Mutex::new(HashMap::new()),
            stats: Mutex::new(StatsAccumulator {
                total: 0,
                completed: 0,
                timed_out: 0,
                avg_wait_us: 0,
            }),
            wake: wake.0,
        });
        let thread_control = Arc::clone(&control);
        let monitor = thread::Builder::new()
            .name("dx12-async-fence".to_owned())
            .spawn(move || monitor_loop(thread_control))
            .map_err(|error| GpuError::ThreadSpawn {
                context: "spawn the dx12 fence monitor",
                message: error.to_string(),
            })?;
        Ok(Self {
            fence,
            queue,
            wake,
            control,
            monitor: Some(monitor),
        })
    }

    /// `queue->Signal(fence, value)`.
    pub fn signal(&self, value: u64) -> Result<(), GpuError> {
        self.queue.signal(&self.fence, value)
    }

    /// The fence's completed value.
    pub fn completed(&self) -> u64 {
        self.fence.get_completed()
    }

    /// Whether the fence reached `value`.
    pub fn is_complete(&self, value: u64) -> bool {
        self.fence.get_completed() >= value
    }

    /// Block until the fence reaches `value`; `timeout_ms == 0` means infinite.
    ///
    /// A timeout is `false`, never an error: that is the Java `dx12AsyncFenceWait` contract.
    pub fn wait(&self, value: u64, timeout_ms: u64) -> bool {
        if self.is_complete(value) {
            return true;
        }
        let timeout = if timeout_ms == 0 {
            None
        } else {
            Some(Duration::from_millis(timeout_ms))
        };
        match self.fence.wait(value, timeout) {
            Ok(()) => true,
            Err(_) => false,
        }
    }

    /// Register a completion callback for `value` (the Java `Dx12FenceCallback` contract).
    ///
    /// An already-complete value invokes the callback immediately on the calling thread; a stopped
    /// manager invokes it with `success = false`; otherwise the monitor thread owns it.
    pub fn register_callback(&self, value: u64, timeout_ms: u64, callback: FenceCallback) -> bool {
        let mut callback = callback;
        {
            let mut stats = self
                .control
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            stats.total += 1;
        }
        if self.is_complete(value) {
            {
                let mut stats = self
                    .control
                    .stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                stats.completed += 1;
            }
            callback(value, true);
            return true;
        }
        if !self.control.running.load(Ordering::Acquire) {
            callback(value, false);
            return false;
        }
        {
            let mut pending = self
                .control
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.insert(
                value,
                PendingCallback {
                    callback,
                    timeout_ms,
                    started: Instant::now(),
                },
            );
        }
        self.control.wake();
        true
    }

    /// Drop a registered callback without invoking it.
    pub fn unregister_callback(&self, value: u64) {
        let mut pending = self
            .control
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.remove(&value);
    }

    /// The callback statistics (the oracle's `getStats`).
    pub fn stats(&self) -> FenceManagerStats {
        let accumulator = self
            .control
            .stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pending = self
            .control
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len() as u64;
        FenceManagerStats {
            total_callbacks: accumulator.total,
            pending_callbacks: pending,
            completed_callbacks: accumulator.completed,
            timed_out_callbacks: accumulator.timed_out,
            avg_wait_us: accumulator.avg_wait_us,
        }
    }

    /// Stop the monitor, drain pending callbacks with `success = false`, close the wake event.
    pub fn shutdown(&mut self) {
        self.control.running.store(false, Ordering::Release);
        self.wake.set();
        if let Some(monitor) = self.monitor.take() {
            if monitor.join().is_err() {
                redstone_diag::log(
                    redstone_diag::Level::Warn,
                    "[dx12-async] the fence monitor thread panicked; pending callbacks are drained \
                     with success=false",
                );
            }
        }
        let drained = self.control.drain();
        for (value, mut pending) in drained {
            let outcome = CallbackOutcome::Cancelled;
            {
                let mut stats = self
                    .control
                    .stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                stats.observe(outcome, pending.started.elapsed());
            }
            (pending.callback)(value, outcome.success());
        }
    }
}

impl Drop for AsyncFenceManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The monitor loop: wait for the earliest pending fence value, process results, repeat.
fn monitor_loop(control: Arc<FenceControl>) {
    // SAFETY: CreateEventW with no owned pointer inputs; auto-reset event waited below.
    let event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(event) => event,
        Err(_) => {
            redstone_diag::log(
                redstone_diag::Level::Error,
                "[dx12-async] fence monitor could not create its wait event; callbacks only fire \
                 on registration",
            );
            return;
        }
    };
    while control.running.load(Ordering::Acquire) {
        let earliest = {
            let pending = control
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.keys().min().copied()
        };
        let Some(earliest) = earliest else {
            // No pending callbacks: sleep until a registration wakes us (or re-check in 100 ms).
            // SAFETY: both handles are valid for this loop; WaitForSingleObject does not close.
            let _ = unsafe { WaitForSingleObject(control.wake_handle(), 100) };
            control.wake_handle_reset();
            control.process();
            continue;
        };
        // SAFETY: `event` is the live auto-reset event; the fence is live for the manager
        // lifetime; SetEventOnCompletion only stores the event and does not take ownership.
        if unsafe { control.fence.SetEventOnCompletion(earliest, event) }.is_err() {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        let handles = [event, control.wake_handle()];
        // SAFETY: both handles are live until after this call; `false` = wait for any.
        let result = unsafe { WaitForMultipleObjects(&handles, false, 100) };
        match result {
            WAIT_OBJECT_0 => control.process(),
            WAIT_TIMEOUT => control.process(),
            code if code.0 == WAIT_OBJECT_0.0 + 1 => {
                control.wake_handle_reset();
                control.process();
            }
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
    // SAFETY: the event was created above and is closed exactly once here.
    let _ = unsafe { CloseHandle(event) };
}

impl FenceControl {
    fn wake_handle_reset(&self) {
        // SAFETY: the wake handle is owned by the manager, which joins this thread before
        // dropping it.
        let _ = unsafe { ResetEvent(self.wake_handle()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_prefers_completion_over_a_simultaneous_timeout() {
        assert_eq!(
            callback_outcome(7, 7, Some(5_000), 1),
            Some(CallbackOutcome::Completed)
        );
        assert_eq!(
            callback_outcome(8, 7, Some(0), 0),
            Some(CallbackOutcome::Completed)
        );
    }

    #[test]
    fn outcome_is_none_until_the_value_completes_or_the_timeout_elapses() {
        assert_eq!(callback_outcome(3, 7, Some(10), 0), None);
        assert_eq!(callback_outcome(3, 7, Some(9), 100), None);
        assert_eq!(
            callback_outcome(3, 7, Some(100), 100),
            Some(CallbackOutcome::TimedOut)
        );
        assert_eq!(
            callback_outcome(3, 7, Some(1_000), 100),
            Some(CallbackOutcome::TimedOut)
        );
    }

    #[test]
    fn success_flag_matches_the_java_contract() {
        assert!(CallbackOutcome::Completed.success());
        assert!(!CallbackOutcome::TimedOut.success());
        assert!(!CallbackOutcome::Cancelled.success());
    }

    #[test]
    fn stats_decay_the_way_the_oracle_did() {
        let mut stats = StatsAccumulator {
            total: 0,
            completed: 0,
            timed_out: 0,
            avg_wait_us: 0,
        };
        stats.observe(CallbackOutcome::Completed, Duration::from_micros(100));
        assert_eq!(stats.avg_wait_us, 50);
        stats.observe(CallbackOutcome::TimedOut, Duration::from_micros(100));
        assert_eq!(stats.avg_wait_us, 75);
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.timed_out, 1);
        // Cancelled is neither completed nor timed out, but still contributes a wait sample.
        stats.observe(CallbackOutcome::Cancelled, Duration::from_micros(0));
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.timed_out, 1);
    }
}
