//! Asynchronous submit/present worker (the frozen oracle's `gRenderThread`).
//!
//! The C++ renderer overlapped GPU submission and Present with the next frame's CPU work:
//! `Dx12CommandEncoderBackend.submit` recorded the frame on the Java render thread, then handed
//! the closed list to a dedicated thread that ran `Close + ExecuteCommandLists + Signal` and
//! `Present` while the render thread continued (`native/src/dx12_device.cpp:7009-7259`,
//! `:7322-7470`). The Rust port retired that thread, so `dx12AsyncRenderBeginFrame` returned
//! `false` and Java fell back to the synchronous `dx12Submit` + `dx12PresentSurface` pair on the
//! render thread every frame.
//!
//! This module restores the protocol with the same four phases:
//!
//! ```text
//! render thread                                  worker thread
//! -------------                                  -------------
//! record commands (list open)
//! asyncRenderBeginFrame(ctx)  --- begin ------>  recording-ready
//! asyncRenderWaitRecordingReady <-- ready -----   wait commands-ready (5 s guard)
//! asyncSendCommandsReady      --- commands --->  Close + Execute + Signal
//!                                                <- submit-done (present NOT yet run)
//! continue recording next frame                  Present
//! asyncRenderWaitComplete     <-- submit-done - (settles at next frame start)
//! acquire next back buffer    --- present gate -> wait presented >= submitted
//! ```
//!
//! The ordering is the oracle's P48 multi-frame policy (`dx12_device.cpp:7113-7129`): the
//! submit-done fence is published **before** Present, so the render thread resumes its next frame
//! while the worker is still presenting. Back-buffer reuse stays safe because the surface state
//! machine (`Surface::acquire`) and the `wait_for_present` gate refuse an acquire until the
//! previous Present was issued ([`crate::state::acquire_surface`]).
//!
//! Safety rules this module keeps:
//!
//! * the worker owns **only** submission and present; allocation Reset and command-list begin stay
//!   on the render thread (`CommandContext::begin`), never here;
//! * every cross-thread reference is a generation-checked `u64` handle resolved under the bridge
//!   mutex at use, never a raw COM pointer kept across threads;
//! * the worker never holds the control mutex while calling into the GPU state, and the GPU state
//!   never waits on the control mutex while holding its own lock (the JNI free functions in
//!   `state.rs` take the control lock *before* the bridge lock), so the two locks cannot deadlock;
//! * teardown (`dx12DestroySurface`/`dx12DestroyCommandEncoder`/`dx12DestroyAsyncRenderer`) first
//!   abandons or settles the in-flight frame and joins the worker, so no thread outlives the
//!   handles it submits against.
//!
//! A frame that is accepted but never reaches `send_commands_ready` is abandoned with a typed
//! timeout counter; Java's synchronous fallback remains available for every rejection (no surface,
//! previous frame unfinished, worker stopped), exactly as the C++ `gAsyncRenderCtx` gate did.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use redstone_diag::{Level, counter, diag, evidence};

use crate::state::BridgeError;

/// Poll granularity of the worker's waits (the oracle's `WaitForSingleObject(..., 500)`).
const WORKER_POLL: Duration = Duration::from_millis(500);

/// The oracle abandons a frame whose commands never arrive after ten 500 ms loops
/// (`dx12_device.cpp:7061-7080`). The test build shortens the window; the protocol (close the
/// stray list, then submit/present so the settle and the swapchain still move) is what the
/// stress tests exercise, not the wall-clock constant.
#[cfg(not(test))]
const COMMANDS_READY_TIMEOUT: Duration = Duration::from_millis(5_000);
#[cfg(test)]
const COMMANDS_READY_TIMEOUT: Duration = Duration::from_millis(150);

/// Bound for a teardown that must wait the worker out when it is wedged in a GPU call.
const TEARDOWN_TIMEOUT: Duration = Duration::from_millis(10_000);

/// Present gate for the next acquire (the oracle's 100 ms `waitForPendingPresents`).
const PRESENT_WAIT_TIMEOUT: Duration = Duration::from_millis(100);

/// How often the worker writes its submit/present profile line.
const PROFILE_EVERY: u64 = 600;

/// The GPU work the worker performs on the render thread's behalf.
///
/// A trait rather than direct `state` calls so the thread protocol can be stress-tested with a
/// fake sink and no D3D12 device; the production sink is [`GpuFrameSink`], which resolves the
/// generation-checked handles through the bridge.
pub(crate) trait FrameSink: Send + Sync + 'static {
    /// The typed failure a submit/present can return (the production sink uses [`BridgeError`]).
    type Error: std::fmt::Display + Send + 'static;

    /// The active surface, or `None` when the window/swapchain is not configured yet.
    fn active_surface(&self) -> Option<u64>;

    /// Close + `ExecuteCommandLists` + `Signal` for one encoder handle.
    fn submit(&self, ctx: u64) -> Result<u64, Self::Error>;

    /// Present the surface's acquired back buffer.
    fn present(&self, surface: u64) -> Result<(), Self::Error>;

    /// Close a list a stalled frame left open (best effort, used by the 5 s guard).
    fn close_stray_list(&self, ctx: u64);
}

// ---------------------------------------------------------------------------
// Control state
// ---------------------------------------------------------------------------

/// Where the worker is in the four-phase protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting for the next `begin_frame` request.
    Idle,
    /// Recording-ready was announced; waiting for `send_commands_ready`.
    Recording,
    /// Inside `ExecuteCommandLists` + `Signal`.
    Submitting,
    /// Inside `Present`.
    Presenting,
}

/// One accepted `begin_frame` request (render thread -> worker).
#[derive(Debug, Clone, Copy)]
struct FrameRequest {
    generation: u64,
    ctx: u64,
    surface: u64,
}

/// The frame the render thread may still settle/guard (`active` until submit completes).
#[derive(Debug, Clone, Copy)]
struct ActiveFrame {
    generation: u64,
    surface: u64,
}

/// The protocol counters and latches, all behind one mutex.
#[derive(Debug)]
struct ControlState {
    phase: Phase,
    /// Monotonic frame number; 0 means "no frame was ever accepted".
    generation: u64,
    /// The begin request the worker has not consumed yet.
    pending: Option<FrameRequest>,
    /// The most recent accepted frame, kept for teardown matching after `clear`/settle.
    inflight: Option<FrameRequest>,
    /// The frame the render thread can still settle (`None` after submit-done).
    active: Option<ActiveFrame>,
    /// Last generation whose recording-ready barrier was reached.
    recording_ready: u64,
    /// Last generation whose commands-ready barrier was signalled.
    commands_ready: u64,
    /// Last generation whose submit (`Execute + Signal`) completed.
    submit_done: u64,
    /// Last generation the render thread or teardown abandoned.
    abandoned: u64,
    /// The oracle's `gAsyncOwnsPresent`: the worker is (or will be) the Present owner.
    owns_present: bool,
    /// Surface of the last submitted frame, so a Present for another surface is not skipped.
    last_present_surface: Option<u64>,
    /// Frames the worker submitted (the oracle's `gSubmittedFrames`).
    submitted: u64,
    /// Frames whose Present was issued or deliberately skipped (`gPresentedFrames`).
    presented: u64,
    /// Accepted async frames (monotonic, used for the profile cadence).
    frames_async: u64,
    /// Rejections: previous frame unfinished / worker busy.
    fallback_previous: u64,
    /// Rejections: no active surface (startup, window teardown).
    fallback_no_surface: u64,
    /// Rejections: worker not running.
    fallback_stopped: u64,
    /// Submit failures (typed error logged once per distinct message).
    submit_failures: u64,
    /// Present failures (typed error logged once per distinct message).
    present_failures: u64,
    /// Commands-ready timeouts (the oracle's 5 s guard).
    timeouts: u64,
    /// Frames abandoned after a successful submit, before Present (teardown/reconfigure).
    skipped_presents: u64,
    /// Cumulative worker-side submit time, for the profile line.
    submit_ns: u128,
    /// Cumulative worker-side Present time, for the profile line.
    present_ns: u128,
    /// Next frame count that emits a profile line.
    profile_next: u64,
    /// First-frame evidence latch.
    engaged_logged: bool,
    /// Last distinct submit/present failure, so a persistent fault logs once.
    last_error: Option<String>,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            generation: 0,
            pending: None,
            inflight: None,
            active: None,
            recording_ready: 0,
            commands_ready: 0,
            submit_done: 0,
            abandoned: 0,
            owns_present: false,
            last_present_surface: None,
            submitted: 0,
            presented: 0,
            frames_async: 0,
            fallback_previous: 0,
            fallback_no_surface: 0,
            fallback_stopped: 0,
            submit_failures: 0,
            present_failures: 0,
            timeouts: 0,
            skipped_presents: 0,
            submit_ns: 0,
            present_ns: 0,
            profile_next: PROFILE_EVERY,
            engaged_logged: false,
            last_error: None,
        }
    }
}

/// Shared control block: the mutex/condvar pair plus the stop flag.
struct Control {
    state: Mutex<ControlState>,
    ready: Condvar,
    running: AtomicBool,
}

impl Control {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ControlState::default()),
            ready: Condvar::new(),
            running: AtomicBool::new(true),
        })
    }

    /// Lock the control state, recovering from a poisoned worker panic like `with_bridge` does.
    fn lock(&self) -> MutexGuard<'_, ControlState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Record one distinct failure as an evidence line; repeats stay silent.
    fn note_error(&self, state: &mut ControlState, what: &str, error: &str) {
        if state.last_error.as_deref() == Some(error) {
            return;
        }
        evidence(format!("[dx12-async] {what}: {error}"));
        state.last_error = Some(error.to_owned());
    }
}

/// A row of the protocol counters (the destroy line, the offscreen stress test).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AsyncStats {
    pub(crate) generation: u64,
    pub(crate) submitted: u64,
    pub(crate) presented: u64,
    pub(crate) frames_async: u64,
    pub(crate) fallback_previous: u64,
    pub(crate) fallback_no_surface: u64,
    pub(crate) fallback_stopped: u64,
    pub(crate) submit_failures: u64,
    pub(crate) present_failures: u64,
    pub(crate) timeouts: u64,
    pub(crate) skipped_presents: u64,
}

impl AsyncStats {
    fn from_state(state: &ControlState) -> Self {
        Self {
            generation: state.generation,
            submitted: state.submitted,
            presented: state.presented,
            frames_async: state.frames_async,
            fallback_previous: state.fallback_previous,
            fallback_no_surface: state.fallback_no_surface,
            fallback_stopped: state.fallback_stopped,
            submit_failures: state.submit_failures,
            present_failures: state.present_failures,
            timeouts: state.timeouts,
            skipped_presents: state.skipped_presents,
        }
    }
}

// ---------------------------------------------------------------------------
// Submitter
// ---------------------------------------------------------------------------

/// One submit/present worker plus the protocol state the render thread drives.
///
/// The frozen oracle also creates exactly one render thread regardless of `workerCount`
/// (`initAsyncRenderer` ignores it, `dx12_device.cpp:7322`): D3D12 has one direct queue and one
/// recording context, so a second submission lane would race the frame handoff rather than add
/// throughput. The requested count is recorded and logged; the lane count stays 1.
pub(crate) struct AsyncSubmitter<S: FrameSink> {
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
    /// The `workerCount` Java asked for (evidence only).
    requested_workers: u32,
    /// `false` once the worker has been joined.
    joined: bool,
    /// The worker's sink; kept alive for the process-wide submitter's lifetime.
    sink: Arc<S>,
}

impl<S: FrameSink> AsyncSubmitter<S> {
    /// Start the worker. `requested_workers` is the ABI argument, clamped by [`init`].
    pub(crate) fn start(sink: S, requested_workers: u32) -> Self {
        let control = Control::new();
        let sink = Arc::new(sink);
        let worker_sink = Arc::clone(&sink);
        let worker_control = Arc::clone(&control);
        let worker = thread::Builder::new()
            .name("dx12-async-submit".to_owned())
            .spawn(move || worker_loop(worker_control, worker_sink))
            .expect("spawn the dx12 async submit worker");
        evidence(format!(
            "[dx12-async] init: worker=1 requested={requested_workers} (single submission lane; \
             D3D12 has one direct queue)"
        ));
        counter!("native.async.init").inc();
        Self {
            control,
            worker: Some(worker),
            requested_workers,
            joined: false,
            sink,
        }
    }

    /// Accept one frame for the worker. `false` keeps Java on the synchronous fallback.
    ///
    /// The active surface is read *before* the control lock: the GPU state takes the bridge
    /// mutex, and keeping that acquisition outside the control lock preserves the
    /// control-then-bridge order every other caller uses.
    pub(crate) fn begin_frame(&self, ctx: u64) -> bool {
        let Some(surface) = self.sink().active_surface() else {
            let mut state = self.control.lock();
            state.fallback_no_surface += 1;
            return false;
        };
        let mut state = self.control.lock();
        if !self.control.is_running() {
            state.fallback_stopped += 1;
            return false;
        }
        // A completed frame whose settle timed out is not a permanent latch (the C++ audit item
        // 2.9): drop it so the next frame can engage the worker again.
        if state
            .active
            .is_some_and(|active| state.submit_done >= active.generation)
        {
            state.active = None;
        }
        if state.phase != Phase::Idle || state.pending.is_some() || state.active.is_some() {
            state.fallback_previous += 1;
            return false;
        }
        state.generation += 1;
        let generation = state.generation;
        let request = FrameRequest {
            generation,
            ctx,
            surface,
        };
        state.pending = Some(request);
        state.inflight = Some(request);
        state.active = Some(ActiveFrame {
            generation,
            surface,
        });
        state.owns_present = false;
        state.last_present_surface = None;
        state.frames_async += 1;
        let first = !state.engaged_logged;
        state.engaged_logged = true;
        self.control.ready.notify_all();
        if first {
            evidence(format!(
                "[dx12-async] async frame engaged (first): ctx=0x{ctx:016X} \
                 surface=0x{surface:016X} generation={generation}"
            ));
        }
        counter!("native.async.frames").inc();
        true
    }

    /// `dx12AsyncRenderIsRecordingReady` (non-blocking query of the barrier).
    pub(crate) fn is_recording_ready(&self) -> bool {
        let state = self.control.lock();
        self.control.is_running()
            && state.recording_ready >= state.generation
            && state.generation > 0
    }

    /// `dx12AsyncRenderWaitRecordingReady`: block until the worker announces the barrier.
    pub(crate) fn wait_recording_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.control.lock();
        let generation = state.generation;
        if generation == 0 {
            return false;
        }
        loop {
            if state.recording_ready >= generation {
                return true;
            }
            if !self.control.is_running() || state.abandoned >= generation {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                evidence(format!(
                    "[dx12-async] waitRecordingReady TIMEOUT generation={generation} phase={:?}",
                    state.phase
                ));
                counter!("native.async.recording_ready.timeout").inc();
                return false;
            }
            let (guard, _) = self
                .control
                .ready
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }

    /// `dx12AsyncSendCommandsReady`: the render thread finished recording the frame.
    ///
    /// The oracle ignores its `ctx` argument here and signals the one manual-reset event
    /// (`asyncSendCommandsReady`, `dx12_device.cpp:7462-7466`). The generation makes a stale
    /// signal harmless: a new `begin_frame` bumps it, so an old signal can never close a later
    /// frame's list. The boolean is the ABI's (Java declares `boolean`, C++ returned `void`).
    pub(crate) fn send_commands_ready(&self, _ctx: u64) -> bool {
        if !self.control.is_running() {
            return false;
        }
        let mut state = self.control.lock();
        state.commands_ready = state.generation;
        self.control.ready.notify_all();
        counter!("native.async.commands_ready").inc();
        true
    }

    /// `dx12AsyncRenderWaitComplete`: block until the frame's `ExecuteCommandLists + Signal`.
    ///
    /// A timeout while the worker is still waiting for commands is a latch, not a wedged GPU:
    /// the frame is abandoned so a later `begin_frame` can engage the worker again once it is
    /// idle (the C++ audit item 2.9 leaves `gAsyncRenderCtx` set forever). A timeout during
    /// submit/present is *not* unlatched, because the worker still owns the command list.
    pub(crate) fn wait_complete(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.control.lock();
        let generation = state.generation;
        if generation == 0 {
            return true;
        }
        loop {
            if state.submit_done >= generation {
                if state
                    .active
                    .is_some_and(|active| active.generation == generation)
                {
                    state.active = None;
                }
                diag!(
                    Level::Debug,
                    "[dx12-async] waitComplete ok generation={generation}"
                );
                return true;
            }
            if !self.control.is_running() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                evidence(format!(
                    "[dx12-async] waitComplete TIMEOUT generation={generation} phase={:?} \
                     submitted={} presented={}",
                    state.phase, state.submitted, state.presented
                ));
                counter!("native.async.wait_complete.timeout").inc();
                state.timeouts += 1;
                if state.phase == Phase::Recording {
                    state.abandoned = generation;
                    state.active = None;
                    self.control.ready.notify_all();
                }
                return false;
            }
            let (guard, _) = self
                .control
                .ready
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }

    /// `dx12ClearAsyncRenderCtx`: drop the current frame (Java's recording-ready fallback).
    ///
    /// The worker keeps its own request snapshot; setting `abandoned` makes it drop the frame
    /// without closing the list Java is about to take over (`Dx12CommandEncoderBackend.submit`
    /// then calls `dx12BeginCommandList` + `dx12Submit` on the same context).
    pub(crate) fn clear(&self) {
        let mut state = self.control.lock();
        if let Some(active) = state.active {
            state.abandoned = state.abandoned.max(active.generation);
            state.active = None;
        }
        if let Some(pending) = state.pending {
            state.abandoned = state.abandoned.max(pending.generation);
        }
        state.owns_present = false;
        state.last_present_surface = None;
        self.control.ready.notify_all();
        diag!(
            Level::Debug,
            "[dx12-async] clear: generation={} abandoned={}",
            state.generation,
            state.abandoned
        );
        counter!("native.async.clear").inc();
    }

    /// Whether the worker owns (or is about to own) the Present for `surface`.
    ///
    /// This is the oracle's `gAsyncOwnsPresent || gAsyncRenderCtx != nullptr` guard
    /// (`jni_bridge_p5.cpp:344-366`), scoped to the async frame's surface so a second surface
    /// (a capture target, a reopened window) still presents synchronously.
    pub(crate) fn owns_present(&self, surface: u64) -> bool {
        let state = self.control.lock();
        let active_matches = state.active.is_some_and(|active| active.surface == surface);
        let submitted_matches = state.owns_present && state.last_present_surface == Some(surface);
        active_matches || submitted_matches
    }

    /// Wait until the previous frame's Present was issued (the acquire gate).
    ///
    /// The worker publishes submit-done before Present, so this is usually a no-op; when the
    /// worker is behind it is the oracle's `waitForPendingPresents` 100 ms bound
    /// (`dx12_device.cpp:7279-7288`). A timeout is evidence, never an error: the surface state
    /// machine rejects a premature acquire and Java skips that frame's blit.
    pub(crate) fn wait_for_present(&self) {
        let deadline = Instant::now() + PRESENT_WAIT_TIMEOUT;
        let mut state = self.control.lock();
        loop {
            if state.presented >= state.submitted {
                return;
            }
            if !self.control.is_running() {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                evidence(format!(
                    "[dx12-async] waitForPendingPresents TIMEOUT submitted={} presented={} \
                     phase={:?}",
                    state.submitted, state.presented, state.phase
                ));
                counter!("native.async.present.timeout").inc();
                return;
            }
            let (guard, _) = self
                .control
                .ready
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }

    /// Wait until the worker is idle for a teardown window; `false` on timeout (logged).
    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.control.lock();
        loop {
            if state.phase == Phase::Idle && state.pending.is_none() {
                return true;
            }
            if !self.control.is_running() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                evidence(format!(
                    "[dx12-async] waitIdle TIMEOUT phase={:?} generation={}",
                    state.phase, state.generation
                ));
                counter!("native.async.wait_idle.timeout").inc();
                return false;
            }
            let (guard, _) = self
                .control
                .ready
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }

    /// Abandon an in-flight frame that submits to `ctx`, then wait the worker out.
    ///
    /// Called before `dx12DestroyCommandEncoder` so the worker can never submit a context the
    /// registry is about to drop. Frames on other contexts are untouched.
    pub(crate) fn quiesce_if_ctx(&self, ctx: u64) -> bool {
        let mut state = self.control.lock();
        let matches = state.inflight.is_some_and(|frame| frame.ctx == ctx);
        if !matches {
            return true;
        }
        if let Some(active) = state.active {
            state.abandoned = state.abandoned.max(active.generation);
            state.active = None;
        }
        if let Some(pending) = state.pending {
            state.abandoned = state.abandoned.max(pending.generation);
        }
        state.owns_present = false;
        state.last_present_surface = None;
        self.control.ready.notify_all();
        counter!("native.async.quiesce.ctx").inc();
        drop(state);
        self.wait_idle(TEARDOWN_TIMEOUT)
    }

    /// Abandon an in-flight frame that presents `surface`, then wait the worker out.
    pub(crate) fn quiesce_if_surface(&self, surface: u64) -> bool {
        let mut state = self.control.lock();
        let matches = state.inflight.is_some_and(|frame| frame.surface == surface);
        if !matches {
            return true;
        }
        if let Some(active) = state.active {
            state.abandoned = state.abandoned.max(active.generation);
            state.active = None;
        }
        if let Some(pending) = state.pending {
            state.abandoned = state.abandoned.max(pending.generation);
        }
        state.owns_present = false;
        state.last_present_surface = None;
        self.control.ready.notify_all();
        counter!("native.async.quiesce.surface").inc();
        drop(state);
        self.wait_idle(TEARDOWN_TIMEOUT)
    }

    /// A copy of the protocol counters.
    #[cfg(test)]
    pub(crate) fn stats(&self) -> AsyncStats {
        AsyncStats::from_state(&self.control.lock())
    }

    /// Whether the worker still runs (tests).
    #[cfg(test)]
    pub(crate) fn running(&self) -> bool {
        self.control.is_running()
    }

    fn sink(&self) -> &S {
        &self.sink
    }

    /// Stop and join the worker. Idempotent.
    pub(crate) fn shutdown(&mut self) {
        if self.joined {
            return;
        }
        self.joined = true;
        self.control.running.store(false, Ordering::Release);
        self.control.ready.notify_all();
        let Some(worker) = self.worker.take() else {
            return;
        };
        if worker.join().is_err() {
            evidence("[dx12-async] destroy: the submit worker panicked; thread already gone");
        }
        let state = self.control.lock();
        let stats = AsyncStats::from_state(&state);
        let submit_us = average_us(stats.submitted, state.submit_ns);
        let present_us = average_us(stats.presented, state.present_ns);
        evidence(format!(
            "[dx12-async] destroy: requested={} asyncFrames={} submitted={} presented={} \
             fallbackPrevious={} fallbackNoSurface={} fallbackStopped={} submitFailures={} \
             presentFailures={} timeouts={} skippedPresents={} submitAvg={submit_us}us \
             presentAvg={present_us}us",
            self.requested_workers,
            stats.frames_async,
            stats.submitted,
            stats.presented,
            stats.fallback_previous,
            stats.fallback_no_surface,
            stats.fallback_stopped,
            stats.submit_failures,
            stats.present_failures,
            stats.timeouts,
            stats.skipped_presents,
        ));
        counter!("native.async.destroy").inc();
    }
}

impl<S: FrameSink> Drop for AsyncSubmitter<S> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn average_us(count: u64, total_ns: u128) -> u64 {
    if count == 0 {
        return 0;
    }
    (total_ns / u128::from(count) / 1_000) as u64
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

enum CommandWait {
    /// `send_commands_ready` arrived: submit and present the frame.
    Ready,
    /// The render thread abandoned the frame (`clear`/teardown): drop it, own no list.
    Abandoned,
    /// No commands for 5 s: close the stray list, then submit/present like the oracle.
    TimedOut,
    /// The submitter is shutting down.
    Stop,
}

fn wait_for_request(control: &Control) -> Option<FrameRequest> {
    let mut state = control.lock();
    loop {
        if !control.is_running() {
            return None;
        }
        if let Some(request) = state.pending.take() {
            return Some(request);
        }
        let (guard, _) = control
            .ready
            .wait_timeout(state, WORKER_POLL)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = guard;
    }
}

fn wait_for_commands(control: &Control, generation: u64) -> CommandWait {
    let deadline = Instant::now() + COMMANDS_READY_TIMEOUT;
    let mut state = control.lock();
    loop {
        if !control.is_running() {
            return CommandWait::Stop;
        }
        if state.abandoned >= generation {
            return CommandWait::Abandoned;
        }
        if state.commands_ready >= generation {
            return CommandWait::Ready;
        }
        let now = Instant::now();
        if now >= deadline {
            return CommandWait::TimedOut;
        }
        let (guard, _) = control
            .ready
            .wait_timeout(state, deadline - now)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = guard;
    }
}

/// Publish submit-done and hand Present ownership to the worker (the oracle's P48 order).
fn finish_submit(control: &Control, request: FrameRequest, elapsed_ns: u128) {
    let mut state = control.lock();
    state.submit_ns += elapsed_ns;
    state.submitted += 1;
    state.submit_done = request.generation;
    state.owns_present = true;
    state.last_present_surface = Some(request.surface);
    state.active = None;
    state.phase = Phase::Presenting;
    control.ready.notify_all();
}

/// Publish a failed submit: the render thread's settle must not wait, and Java's synchronous
/// Present takes the frame over (the oracle clears its context and sets submit-done,
/// `dx12_device.cpp:7087-7092`).
fn finish_failed_submit(control: &Control, request: FrameRequest, error: &str) {
    let mut state = control.lock();
    state.submit_failures += 1;
    state.submit_done = request.generation;
    state.owns_present = false;
    state.last_present_surface = None;
    state.active = None;
    state.phase = Phase::Idle;
    control.note_error(&mut state, "submit failed", error);
    control.ready.notify_all();
}

fn finish_abandoned(control: &Control, generation: u64) {
    let mut state = control.lock();
    state.abandoned = state.abandoned.max(generation);
    state.submit_done = generation;
    state.owns_present = false;
    state.last_present_surface = None;
    if state
        .active
        .is_some_and(|active| active.generation == generation)
    {
        state.active = None;
    }
    state.phase = Phase::Idle;
    control.ready.notify_all();
    counter!("native.async.frame.abandoned").inc();
}

fn maybe_profile(control: &Control) {
    let mut state = control.lock();
    if state.frames_async < state.profile_next {
        return;
    }
    state.profile_next += PROFILE_EVERY;
    let submit_us = average_us(state.submitted, state.submit_ns);
    let present_us = average_us(state.presented, state.present_ns);
    evidence(format!(
        "[dx12-async] frames={} submitted={} presented={} submitAvg={submit_us}us \
         presentAvg={present_us}us fallback=prev:{} none:{} fails={}/{} timeouts={}",
        state.frames_async,
        state.submitted,
        state.presented,
        state.fallback_previous,
        state.fallback_no_surface,
        state.submit_failures,
        state.present_failures,
        state.timeouts,
    ));
}

fn worker_loop<S: FrameSink>(control: Arc<Control>, sink: Arc<S>) {
    while let Some(request) = wait_for_request(&control) {
        if !control.is_running() {
            break;
        }
        // A panic inside one frame must not leave the render thread waiting on a settle that can
        // never arrive: stop the worker and let Java's synchronous fallback take over.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_frame(&control, sink.as_ref(), request);
        }));
        if outcome.is_err() {
            evidence(
                "[dx12-async] the submit worker panicked; the async path stops and Java keeps the \
                 synchronous fallback",
            );
            control.running.store(false, Ordering::Release);
            break;
        }
    }

    // A worker that exits (shutdown) must not leave a teardown waiting on a phase it will never
    // leave; `shutdown` joins this thread, so only the state flags need draining here.
    let mut state = control.lock();
    state.phase = Phase::Idle;
    state.pending = None;
    control.running.store(false, Ordering::Release);
    control.ready.notify_all();
}

fn run_frame<S: FrameSink>(control: &Control, sink: &S, request: FrameRequest) {
    // Phase 1: announce recording-ready *without touching the command list* (the oracle's P33
    // fix: Reset/begin stay on the render thread, `dx12_device.cpp:7033-7044`).
    {
        let mut state = control.lock();
        state.phase = Phase::Recording;
        state.recording_ready = request.generation;
        control.ready.notify_all();
    }
    diag!(
        Level::Debug,
        "[dx12-async] recordingReady generation={} ctx=0x{:016X}",
        request.generation,
        request.ctx
    );

    // Phase 2: wait for the render thread's commands (5 s guard in production).
    match wait_for_commands(control, request.generation) {
        CommandWait::Ready => {}
        CommandWait::Abandoned | CommandWait::Stop => {
            finish_abandoned(control, request.generation);
            return;
        }
        CommandWait::TimedOut => {
            {
                let mut state = control.lock();
                state.timeouts += 1;
                evidence(format!(
                    "[dx12-async] commandsReady TIMEOUT generation={} ctx=0x{:016X} \
                     after {}ms, abandoning the recording",
                    request.generation,
                    request.ctx,
                    COMMANDS_READY_TIMEOUT.as_millis()
                ));
            }
            counter!("native.async.commands_ready.timeout").inc();
            // The oracle closes the stray list and still runs submit/present so the render
            // thread's settle and the swapchain both move forward (`:7067-7079`). Rust's
            // `CommandContext::submit` is a no-op execute on a closed list.
            sink.close_stray_list(request.ctx);
        }
    }

    // Phase 3: Close + ExecuteCommandLists + Signal on the worker.
    {
        let mut state = control.lock();
        state.phase = Phase::Submitting;
    }
    let started = Instant::now();
    match sink.submit(request.ctx) {
        Ok(value) => {
            diag!(
                Level::Debug,
                "[dx12-async] submit ok generation={} fence={value}",
                request.generation
            );
            finish_submit(control, request, started.elapsed().as_nanos());
            counter!("native.async.submit").inc();
        }
        Err(error) => {
            let text = error.to_string();
            finish_failed_submit(control, request, &text);
            counter!("native.async.submit.failed").inc();
            return;
        }
    }

    // Phase 4: Present on the worker. A teardown (`clear`/`quiesce`) that arrived while the
    // submit was in flight hands Present to whoever took the frame over.
    {
        let mut state = control.lock();
        if state.abandoned >= request.generation {
            state.skipped_presents += 1;
            state.presented += 1;
            state.owns_present = false;
            state.phase = Phase::Idle;
            control.ready.notify_all();
            return;
        }
        state.phase = Phase::Presenting;
    }
    let started = Instant::now();
    let presented = sink.present(request.surface);
    {
        let mut state = control.lock();
        state.present_ns += started.elapsed().as_nanos();
        // The oracle increments its presented-frame counter after presenting regardless of the
        // DXGI status (`dx12_device.cpp:7219-7224`); the gate must not stall on a status the
        // render thread cannot fix either.
        state.presented += 1;
        state.phase = Phase::Idle;
        match presented {
            Ok(()) => {
                counter!("native.async.present").inc();
            }
            Err(error) => {
                state.present_failures += 1;
                let text = error.to_string();
                control.note_error(&mut state, "present failed", &text);
                counter!("native.async.present.failed").inc();
            }
        }
        control.ready.notify_all();
    }
    maybe_profile(control);
}

// ---------------------------------------------------------------------------
// Production sink and process-wide slot
// ---------------------------------------------------------------------------

/// The production [`FrameSink`]: every call goes through the generation-checked bridge.
struct GpuFrameSink;

impl FrameSink for GpuFrameSink {
    type Error = BridgeError;

    fn active_surface(&self) -> Option<u64> {
        match crate::state::active_surface_handle() {
            0 => None,
            handle => Some(handle),
        }
    }

    fn submit(&self, ctx: u64) -> Result<u64, BridgeError> {
        crate::state::async_submit_frame(ctx)
    }

    fn present(&self, surface: u64) -> Result<(), BridgeError> {
        crate::state::async_present_frame(surface)
    }

    fn close_stray_list(&self, ctx: u64) {
        crate::state::async_close_stray_list(ctx);
    }
}

/// Process-wide submitter. `None` before `dx12InitAsyncRenderer` / after destroy.
static ASYNC: Mutex<Option<AsyncSubmitter<GpuFrameSink>>> = Mutex::new(None);

fn slot() -> MutexGuard<'static, Option<AsyncSubmitter<GpuFrameSink>>> {
    ASYNC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `dx12InitAsyncRenderer`: start the worker (idempotent).
///
/// The device must already exist for the first `begin_frame` to find a surface, but starting
/// without one is harmless: every frame falls back to the synchronous path until the window is
/// configured, which is exactly the oracle's `no active surface, fallback sync` branch.
pub(crate) fn init(worker_count: i32) {
    let mut guard = slot();
    if guard.is_some() {
        evidence("[dx12-async] init: worker already running (ignored)");
        return;
    }
    let requested = worker_count.clamp(1, 8) as u32;
    if crate::state::device_raw_handle() == 0 {
        evidence("[dx12-async] init: no device yet; async frames fall back until it exists");
    }
    *guard = Some(AsyncSubmitter::start(GpuFrameSink, requested));
}

/// `dx12DestroyAsyncRenderer`: stop and join the worker (idempotent).
pub(crate) fn destroy() {
    let submitter = { slot().take() };
    if let Some(mut submitter) = submitter {
        submitter.shutdown();
    }
}

/// `dx12AsyncRenderBeginFrame`.
pub(crate) fn begin_frame(ctx: u64) -> bool {
    match slot().as_ref() {
        Some(submitter) => submitter.begin_frame(ctx),
        None => false,
    }
}

/// `dx12AsyncRenderIsRecordingReady`.
pub(crate) fn is_recording_ready() -> bool {
    slot()
        .as_ref()
        .is_some_and(AsyncSubmitter::is_recording_ready)
}

/// `dx12AsyncRenderWaitRecordingReady` (`timeout_ms <= 0` polls once).
pub(crate) fn wait_recording_ready(timeout_ms: i64) -> bool {
    match slot().as_ref() {
        Some(submitter) => submitter.wait_recording_ready(millis(timeout_ms)),
        None => false,
    }
}

/// `dx12AsyncSendCommandsReady`.
pub(crate) fn send_commands_ready(ctx: u64) -> bool {
    match slot().as_ref() {
        Some(submitter) => submitter.send_commands_ready(ctx),
        None => false,
    }
}

/// `dx12AsyncRenderWaitComplete`.
pub(crate) fn wait_complete(timeout_ms: i64) -> bool {
    match slot().as_ref() {
        Some(submitter) => submitter.wait_complete(millis(timeout_ms)),
        None => false,
    }
}

/// `dx12ClearAsyncRenderCtx`.
pub(crate) fn clear() {
    if let Some(submitter) = slot().as_ref() {
        submitter.clear();
    }
}

/// Whether the worker owns the Present for `surface` (the Java present/FSR skip guard).
pub(crate) fn owns_present(surface: u64) -> bool {
    slot()
        .as_ref()
        .is_some_and(|submitter| submitter.owns_present(surface))
}

/// Wait for the previous frame's Present before acquiring the next back buffer.
pub(crate) fn wait_for_present() {
    if let Some(submitter) = slot().as_ref() {
        submitter.wait_for_present();
    }
}

/// Abandon a frame on `ctx` before the command encoder is destroyed.
pub(crate) fn quiesce_if_ctx(ctx: u64) {
    if let Some(submitter) = slot().as_ref() {
        let _ = submitter.quiesce_if_ctx(ctx);
    }
}

/// Abandon a frame on `surface` before the surface is reconfigured or destroyed.
pub(crate) fn quiesce_if_surface(surface: u64) {
    if let Some(submitter) = slot().as_ref() {
        let _ = submitter.quiesce_if_surface(surface);
    }
}

/// The protocol counters of the running submitter (tests, diagnostics).
#[cfg(test)]
pub(crate) fn stats() -> Option<AsyncStats> {
    slot().as_ref().map(AsyncSubmitter::stats)
}

/// Whether the worker is running.
#[cfg(test)]
pub(crate) fn is_running() -> bool {
    slot()
        .as_ref()
        .is_some_and(|submitter| submitter.control.is_running())
}

fn millis(timeout_ms: i64) -> Duration {
    Duration::from_millis(u64::try_from(timeout_ms).unwrap_or(0))
}

// ---------------------------------------------------------------------------
// Thread-protocol stress tests (no device, no client)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    /// A [`FrameSink`] that records the worker's calls instead of touching D3D12.
    #[derive(Default)]
    struct FakeSink {
        surface: AtomicU64,
        submit_fail: AtomicBool,
        present_fail: AtomicBool,
        calls: StdMutex<Vec<(&'static str, u64)>>,
        stray_closed: StdMutex<Vec<u64>>,
    }

    impl FakeSink {
        fn with_surface(surface: u64) -> Self {
            Self {
                surface: AtomicU64::new(surface),
                ..Self::default()
            }
        }

        fn calls(&self) -> Vec<(&'static str, u64)> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl FrameSink for FakeSink {
        type Error = String;

        fn active_surface(&self) -> Option<u64> {
            match self.surface.load(Ordering::Acquire) {
                0 => None,
                surface => Some(surface),
            }
        }

        fn submit(&self, ctx: u64) -> Result<u64, String> {
            self.calls.lock().expect("calls").push(("submit", ctx));
            if self.submit_fail.load(Ordering::Acquire) {
                return Err("fake typed submit failure".to_owned());
            }
            Ok(ctx.wrapping_add(1))
        }

        fn present(&self, surface: u64) -> Result<(), String> {
            self.calls.lock().expect("calls").push(("present", surface));
            if self.present_fail.load(Ordering::Acquire) {
                return Err("fake typed present failure".to_owned());
            }
            Ok(())
        }

        fn close_stray_list(&self, ctx: u64) {
            self.stray_closed.lock().expect("stray").push(ctx);
        }
    }

    fn wait_until<F: Fn() -> bool>(what: &str, condition: F) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if condition() {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn a_frame_round_trips_submit_then_present_on_the_worker() {
        let sink = FakeSink::with_surface(0x5);
        let submitter = AsyncSubmitter::start(sink, 1);
        assert!(submitter.begin_frame(0xA));
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        assert!(submitter.send_commands_ready(0xA));
        assert!(submitter.wait_complete(Duration::from_secs(2)));
        submitter.wait_for_present();
        assert!(submitter.wait_idle(Duration::from_secs(2)));

        let stats = submitter.stats();
        assert_eq!(stats.frames_async, 1);
        assert_eq!(stats.submitted, 1);
        assert_eq!(stats.presented, 1);
        assert_eq!(stats.fallback_previous, 0);
        assert_eq!(stats.fallback_no_surface, 0);
        assert_eq!(stats.submit_failures, 0);
        assert_eq!(stats.present_failures, 0);
        assert_eq!(
            submitter.sink().calls(),
            vec![("submit", 0xA), ("present", 0x5)],
            "the worker must close/execute before it presents"
        );
    }

    #[test]
    fn no_surface_and_an_unfinished_frame_keep_the_synchronous_fallback() {
        let sink = FakeSink::with_surface(0);
        let submitter = AsyncSubmitter::start(sink, 1);
        assert!(!submitter.begin_frame(0xA), "no surface -> Java fallback");
        assert_eq!(submitter.stats().fallback_no_surface, 1);
        assert!(!submitter.is_recording_ready());

        // Give the sink a surface: the frame now engages, but a second begin is rejected while
        // the first frame is still in flight.
        submitter.sink().surface.store(0x5, Ordering::Release);
        assert!(submitter.begin_frame(0xA));
        assert!(!submitter.begin_frame(0xB), "previous frame not complete");
        assert_eq!(submitter.stats().fallback_previous, 1);
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        assert!(submitter.send_commands_ready(0xA));
        assert!(submitter.wait_complete(Duration::from_secs(2)));
        assert!(submitter.wait_idle(Duration::from_secs(2)));
        assert!(
            submitter.begin_frame(0xB),
            "the gate reopens after the settle"
        );
    }

    #[test]
    fn the_settle_timeout_unlatches_instead_of_wedging_the_async_path() {
        let sink = FakeSink::with_surface(0x5);
        let mut submitter = AsyncSubmitter::start(sink, 1);
        assert!(submitter.begin_frame(0xA));
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        // The render thread never sends commands: the settle times out and recovers the latch
        // (the frozen C++ left `gAsyncRenderCtx` set forever — audit item 2.9).
        assert!(!submitter.wait_complete(Duration::from_millis(20)));
        assert_eq!(submitter.stats().timeouts, 1);
        assert!(submitter.wait_idle(Duration::from_secs(2)));
        assert!(
            submitter.begin_frame(0xB),
            "a settle timeout must not disable the async path permanently"
        );
        // Shut the second frame down without commands; the worker must exit promptly.
        let started = Instant::now();
        submitter.shutdown();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "shutdown must wake a worker waiting for commands"
        );
        assert!(!submitter.running());
    }

    #[test]
    fn clear_drops_the_frame_and_reopens_the_gate() {
        let sink = FakeSink::with_surface(0x5);
        let submitter = AsyncSubmitter::start(sink, 1);
        assert!(submitter.begin_frame(0xA));
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        submitter.clear();
        assert!(submitter.quiesce_if_ctx(0xA), "the worker must reach idle");
        assert!(
            submitter.quiesce_if_surface(0x5),
            "no frame matches anymore"
        );
        assert!(submitter.begin_frame(0xB));
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        assert!(submitter.send_commands_ready(0xB));
        assert!(submitter.wait_complete(Duration::from_secs(2)));
        assert!(submitter.wait_idle(Duration::from_secs(2)));
        assert_eq!(
            submitter.stats().submitted,
            1,
            "the abandoned frame was never submitted"
        );
    }

    #[test]
    fn a_typed_submit_failure_settles_without_presenting() {
        let sink = FakeSink::with_surface(0x5);
        sink.submit_fail.store(true, Ordering::Release);
        let submitter = AsyncSubmitter::start(sink, 1);
        assert!(submitter.begin_frame(0xA));
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        assert!(submitter.send_commands_ready(0xA));
        assert!(submitter.wait_complete(Duration::from_secs(2)));
        assert!(submitter.wait_idle(Duration::from_secs(2)));
        let stats = submitter.stats();
        assert_eq!(stats.submit_failures, 1);
        assert_eq!(stats.submitted, 0);
        assert_eq!(stats.presented, 0);
        assert!(
            !submitter.owns_present(0x5),
            "Java's sync Present takes over"
        );
        assert_eq!(
            submitter.sink().calls(),
            vec![("submit", 0xA)],
            "a failed submit must not reach Present"
        );
    }

    #[test]
    fn a_present_failure_still_completes_the_frame_and_the_next_one_engages() {
        let sink = FakeSink::with_surface(0x5);
        sink.present_fail.store(true, Ordering::Release);
        let submitter = AsyncSubmitter::start(sink, 1);
        assert!(submitter.begin_frame(0xA));
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        assert!(submitter.send_commands_ready(0xA));
        assert!(submitter.wait_complete(Duration::from_secs(2)));
        submitter.wait_for_present();
        assert!(submitter.wait_idle(Duration::from_secs(2)));
        let stats = submitter.stats();
        assert_eq!(stats.submitted, 1);
        assert_eq!(stats.presented, 1);
        assert_eq!(stats.present_failures, 1);
        assert!(submitter.begin_frame(0xB));
    }

    #[test]
    fn the_commands_ready_guard_closes_a_stray_list_and_still_submits() {
        let sink = FakeSink::with_surface(0x5);
        let submitter = AsyncSubmitter::start(sink, 1);
        assert!(submitter.begin_frame(0xA));
        assert!(submitter.wait_recording_ready(Duration::from_secs(2)));
        // Do not send commands: the worker's 5 s guard fires, closes the list and still runs
        // submit/present so the frame settles (the oracle's timeout branch, :7067-7079).
        wait_until("the commands-ready guard", || {
            submitter.stats().timeouts == 1
        });
        assert!(submitter.wait_complete(Duration::from_secs(2)));
        assert!(submitter.wait_idle(Duration::from_secs(2)));
        assert_eq!(submitter.stats().submitted, 1);
        assert_eq!(submitter.stats().presented, 1);
        assert_eq!(
            *submitter.sink().stray_closed.lock().expect("stray"),
            vec![0xA]
        );
    }

    #[test]
    fn two_hundred_frames_round_trip_without_a_fallback_or_a_race() {
        let sink = FakeSink::with_surface(0x5);
        let submitter = AsyncSubmitter::start(sink, 1);
        const FRAMES: u64 = 200;
        for frame in 0..FRAMES {
            assert!(submitter.begin_frame(0x100 + frame), "frame {frame}: begin");
            assert!(
                submitter.wait_recording_ready(Duration::from_secs(2)),
                "frame {frame}: recording ready"
            );
            assert!(
                submitter.send_commands_ready(0x100 + frame),
                "frame {frame}: commands"
            );
            assert!(
                submitter.wait_complete(Duration::from_secs(2)),
                "frame {frame}: submit"
            );
            submitter.wait_for_present();
        }
        assert!(submitter.wait_idle(Duration::from_secs(2)));
        let stats = submitter.stats();
        assert_eq!(stats.frames_async, FRAMES);
        assert_eq!(stats.submitted, FRAMES);
        assert_eq!(stats.presented, FRAMES);
        assert_eq!(stats.fallback_previous, 0);
        assert_eq!(stats.submit_failures, 0);
        assert_eq!(stats.present_failures, 0);
        assert_eq!(stats.timeouts, 0);
        // The strict submit -> present alternation holds for every frame.
        let calls = submitter.sink().calls();
        assert_eq!(calls.len() as u64, FRAMES * 2);
        for pair in calls.chunks_exact(2) {
            assert_eq!(pair[0].0, "submit");
            assert_eq!(pair[1].0, "present");
            assert_eq!(pair[1].1, 0x5);
        }
    }
}
