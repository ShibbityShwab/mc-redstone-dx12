//! Async GPU pass timestamp ring for the opt-in benchmark timing mode (X-033 / INF-01).
//!
//! # What this is
//!
//! `DX12_GPU_TIMING=1` makes the native bridge create one [`GpuPassTimers`] per device session.
//! It owns a single `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap with
//! [`TIMING_RING_SLOTS`] independent slot ranges and one `READBACK` buffer of the same size.
//! Pass boundaries record `EndQuery(TIMESTAMP)` into the caller's **already open** command list;
//! nothing is submitted and nothing waits at record time. When the encoder is submitted
//! (`Bridge::submit_command_list`), the bridge asks the ring to record the frame-end timestamp
//! and one `ResolveQueryData` for this capture into the slot's readback slice on that same open
//! list, and only then closes + executes the list. The ring never submits a command list of its
//! own and never calls `device.wait_idle`, `Fence::wait` or the blocking `QueryHeap::read` path.
//!
//! After the submission's fence value has completed, [`GpuPassTimers::poll`] reaps the slot with
//! a non-blocking `ID3D12Fence::GetCompletedValue` comparison, maps the readback slice, pairs the
//! raw ticks and pushes a [`FrameTiming`] into a bounded report queue. [`GpuPassTimers::drain_report`]
//! renders the queue as the self-describing text ABI of `dx12GpuTimingPoll`.
//!
//! # What is measured (and what is not)
//!
//! * Every named pass is the GPU time between two timestamps recorded back-to-back around the
//!   native dispatch call on the app's direct queue, so it includes queue-side work between the
//!   two `EndQuery` calls (for example barriers and copies recorded inside the wrapped call), not
//!   just the shader's execution time.
//! * The whole-capture span (`full_us`) runs from the first timestamp recorded in the capture to
//!   the frame-end timestamp recorded immediately before `ResolveQueryData` at submit. It covers
//!   every command on that list from the first instrumented pass to the end of the list, so it
//!   includes uninstrumented work recorded in that window and excludes work before the first
//!   instrumented pass.
//! * AMD Frame Generation generates and presents interpolated frames on FFX's own queue/thread.
//!   Those frames are not submitted through this bridge and therefore have **no** app-queue rows
//!   here. A `full_us` value describes one application submission, not presented-frame cadence.
//! * Other queues/encoders, compute-only helper lists, and work that a driver executes outside the
//!   direct queue are not measured.
//! * Timestamp frequency comes from the direct queue (`ID3D12CommandQueue::GetTimestampFrequency`,
//!   exposed as [`Device::timestamp_frequency`]). A zero frequency disables conversion (all
//!   values are reported as zero) instead of guessing.
//! * A capture is per command-list submission, not per Java frame: if the game submits several
//!   instrumented lists in one Java frame each becomes its own `f seq=...` row, and a list with
//!   no recorded pass boundary produces no row.
//!
//! # Ring, lifetime and failure policy
//!
//! * [`TIMING_RING_SLOTS`] slots of [`TIMING_MAX_QUERIES_PER_SLOT`] timestamps each. A capture
//!   that runs out of queries is dropped whole ([`TimingRingCore::dropped_overflow`]); a capture
//!   that starts while every slot is still in flight is dropped whole
//!   ([`TimingRingCore::dropped_no_slot`]). Neither blocks or waits for the GPU.
//! * Slots become reusable only after `poll` has observed the submission fence complete and has
//!   copied the readback data out. A capture whose list is ended without submit, destroyed, or
//!   whose submit fails is aborted and its slot freed without touching the readback.
//! * Timestamps are only recorded on the encoder that opened the capture. A timestamp write from
//!   another encoder is ignored, so one submission can never resolve a query that was never
//!   performed on its list (debug-layer ERROR 1319).
//! * Timestamp writes go through [`ForeignDispatch`], the existing raw-list guard, which
//!   invalidates the draw-state cache on drop. That is safe at pass boundaries and deliberately
//!   limited to the opt-in timing path; the off path never constructs a ring and only tests an
//!   `Option`.
//! * Endpoint ticks that move backwards are clamped to a zero-length span and counted as an
//!   anomaly; they never wrap around.

#![allow(unsafe_code)] // D3D12 COM calls; every `unsafe` block below carries a SAFETY note.

use std::collections::VecDeque;
use std::fmt::Write as _;

use redstone_diag::{Level, counter, diag};
use thiserror::Error;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP,
    ID3D12GraphicsCommandList, ID3D12QueryHeap,
};

use crate::cmd::{CommandContext, ForeignDispatch};
use crate::contracts::BufferDescription;
use crate::device::Device;
use crate::error::GpuError;
use crate::resource::{Buffer, BufferUsage, MapAccess};

/// Environment variable that opts a device session into asynchronous GPU pass timing.
///
/// Only the exact value `1` enables it; unset, `0`, `true`, whitespace and every other value keep
/// the default-off zero-allocation path.
pub const GPU_TIMING_ENV: &str = "DX12_GPU_TIMING";

/// Number of independent capture slots (frames in flight) in the timestamp ring.
pub const TIMING_RING_SLOTS: usize = 8;

/// Maximum number of timestamps one capture may record (two per pass span plus the frame end).
///
/// 128 keeps the "two spans of every label plus the frame end" invariant (23 × 4 + 1 = 93)
/// comfortably inside one capture even if a frame records the world raster pass more than once.
pub const TIMING_MAX_QUERIES_PER_SLOT: u32 = 128;

/// Total number of timestamp queries in the heap: one contiguous range per slot.
pub const TIMING_HEAP_QUERIES: u32 = TIMING_RING_SLOTS as u32 * TIMING_MAX_QUERIES_PER_SLOT;

/// Size of one resolved timestamp (`UINT64`).
pub const TIMING_BYTES_PER_QUERY: u64 = 8;

/// Maximum number of completed captures waiting for `drain_report` before the oldest are dropped.
pub const TIMING_MAX_QUEUED_REPORTS: usize = 1024;

/// The report text returned by `dx12GpuTimingPoll` when timing is not active for this session.
pub const TIMING_DISABLED_REPORT: &str = "gpuTiming v1 enabled=0\n";

/// Header token of the enabled report; the Java bench requires this exact version marker.
pub const TIMING_REPORT_HEADER: &str = "gpuTiming v1";

/// Every instrumented pass span of the opt-in async timestamp ring.
///
/// The ordinal is the array index used by [`TimingRingCore`]'s open-span table; the label is
/// emitted as `<label>_us` in the report. Only spans that are actually recorded on a capture
/// appear in that capture's report line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum GpuPass {
    /// `dx12RtDispatch`: the authored sun-cone shadow mask dispatch.
    RtShadow = 0,
    /// `dx12RtDispatchRadiance`: the RTGI radiance/legacy mask dispatch.
    RtRadiance = 1,
    /// `dx12RtDispatchReflections`: the water reflection dispatch.
    RtReflections = 2,
    /// `dx12RtDispatchPathTrace`: the opt-in path-trace dispatch, without the RR post-process.
    PathTrace = 3,
    /// `dx12RtDispatchPathTrace`: the AMD Ray Regeneration dispatch of the four raw signals.
    PathTraceRr = 4,
    /// `dx12RtDispatchPathTrace`: the four denoised-output writeback copies.
    PathTraceRrCopy = 5,
    /// `fsr4_blit_path`: the FSR 4 upscale dispatch.
    FsrUpscale = 6,
    /// `dx12RtGbufferFrame`: the shared G-buffer guide dispatch.
    Gbuffer = 7,
    /// `dx12RtDenoiseDispatch` / `dx12RtDenoiseRadianceDispatch`: the legacy / radiance
    /// Ray Regeneration denoiser dispatch.
    RtDenoise = 8,
    /// `dx12RtHandDenoiseDispatch`: the two-pass hand denoiser recording call.
    HandDenoise = 9,
    /// `dx12NrcFrame`: the Radiance Caching update (stages A-D plus provider inference/training).
    NrcUpdate = 10,
    /// `fsr4_blit_path` / `blit_surface`: the copy or scaled blit that writes the final world
    /// image into the acquired back buffer (the output side of the FSR 4 blit path).
    PresentBlit = 11,
    /// `compose_hud_overlay` (FSR 4, scaled-blit and exact-copy present paths): the native HUD
    /// composite draw into the back buffer.
    HudComposite = 12,
    /// `framegen_prepare_frame`: FFX Frame Generation's `Prepare` recording on the app list.
    FgPrepare = 13,
    /// `dx12RtBuildScene`: the BLAS-build / TLAS-rebuild command batch recorded on the app list.
    RtBuild = 14,
    /// The Java-emitted main world raster render pass (`dx12BeginRenderPass` with descriptor label
    /// `Solid` or `Main` to the matching `dx12EndRenderPass`), marked through
    /// `dx12GpuTimingScope`.
    WorldRaster = 15,
    /// Java-emitted 26.4 world frame-graph sky pass (descriptor label `Sky`), marked through
    /// `dx12GpuTimingScope` with selector 2.
    WorldSky = 16,
    /// Java-emitted 26.4 world frame-graph clouds pass (descriptor label `Clouds`), marked through
    /// `dx12GpuTimingScope` with selector 3.
    WorldClouds = 17,
    /// Java-emitted 26.4 world water-mask pre-pass (descriptor label `Water mask`), marked through
    /// `dx12GpuTimingScope` with selector 4.
    WorldWaterMask = 18,
    /// Java-emitted 26.4 world outline pass (descriptor label `Outline`), marked through
    /// `dx12GpuTimingScope` with selector 5.
    WorldOutline = 19,
    /// Java-emitted 26.4 world see-through feature pass (descriptor label `See through features`),
    /// marked through `dx12GpuTimingScope` with selector 6.
    WorldSeeThrough = 20,
    /// Java-emitted 26.4 world always-on-top feature pass (descriptor label
    /// `Always on top features`), marked through `dx12GpuTimingScope` with selector 7.
    WorldAlwaysOnTop = 21,
    /// Java-emitted 26.4 world always-on-top depth integration pass (descriptor label
    /// `Integrate always on top depth`), marked through `dx12GpuTimingScope` with selector 8.
    WorldAlwaysOnTopDepth = 22,
}

/// Number of distinct instrumented passes.
pub const GPU_PASS_COUNT: usize = 23;

/// Report labels indexed by pass ordinal (`<label>_us` is the frame-line token).
pub const GPU_PASS_LABELS: [&str; GPU_PASS_COUNT] = [
    "rt_shadow",
    "rt_radiance",
    "rt_reflections",
    "path_trace",
    "path_trace_rr",
    "path_trace_rr_copy",
    "fsr_upscale",
    "gbuffer",
    "rt_denoise",
    "hand_denoise",
    "nrc_update",
    "present_blit",
    "hud_composite",
    "fg_prepare",
    "rt_build",
    "world_raster",
    "world_sky",
    "world_clouds",
    "world_water_mask",
    "world_outline",
    "world_see_through",
    "world_always_on_top",
    "world_always_on_top_depth",
];

/// Scope selectors accepted by `dx12GpuTimingScope` for the Java-emitted world render passes.
///
/// The numeric values are the Java/native contract (pinned in
/// `renderer/docs/GPU-TIMESTAMPS.md` and the source-contract tests); `0` and unknown ids are
/// ignored by the native export.
pub const TIMING_SCOPE_WORLD_RASTER: u32 = 1;
/// Scope selector for the 26.4 `Sky` render pass.
pub const TIMING_SCOPE_WORLD_SKY: u32 = 2;
/// Scope selector for the 26.4 `Clouds` render pass.
pub const TIMING_SCOPE_WORLD_CLOUDS: u32 = 3;
/// Scope selector for the 26.4 `Water mask` render pass.
pub const TIMING_SCOPE_WORLD_WATER_MASK: u32 = 4;
/// Scope selector for the 26.4 `Outline` render pass.
pub const TIMING_SCOPE_WORLD_OUTLINE: u32 = 5;
/// Scope selector for the 26.4 `See through features` render pass.
pub const TIMING_SCOPE_WORLD_SEE_THROUGH: u32 = 6;
/// Scope selector for the 26.4 `Always on top features` render pass.
pub const TIMING_SCOPE_WORLD_ALWAYS_ON_TOP: u32 = 7;
/// Scope selector for the 26.4 `Integrate always on top depth` render pass.
pub const TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH: u32 = 8;

impl GpuPass {
    /// Every pass in ordinal order.
    pub const ALL: [GpuPass; GPU_PASS_COUNT] = [
        GpuPass::RtShadow,
        GpuPass::RtRadiance,
        GpuPass::RtReflections,
        GpuPass::PathTrace,
        GpuPass::PathTraceRr,
        GpuPass::PathTraceRrCopy,
        GpuPass::FsrUpscale,
        GpuPass::Gbuffer,
        GpuPass::RtDenoise,
        GpuPass::HandDenoise,
        GpuPass::NrcUpdate,
        GpuPass::PresentBlit,
        GpuPass::HudComposite,
        GpuPass::FgPrepare,
        GpuPass::RtBuild,
        GpuPass::WorldRaster,
        GpuPass::WorldSky,
        GpuPass::WorldClouds,
        GpuPass::WorldWaterMask,
        GpuPass::WorldOutline,
        GpuPass::WorldSeeThrough,
        GpuPass::WorldAlwaysOnTop,
        GpuPass::WorldAlwaysOnTopDepth,
    ];

    /// Ordinal used by the ring's open-span table.
    pub const fn ordinal(self) -> usize {
        self as usize
    }

    /// Report label (without the `_us` suffix).
    pub const fn label(self) -> &'static str {
        GPU_PASS_LABELS[self as usize]
    }

    /// Resolve a `dx12GpuTimingScope` selector. Only the explicitly instrumented Java-emitted
    /// scopes exist; anything else is ignored instead of guessing a pass.
    pub const fn from_timing_scope(scope: u32) -> Option<GpuPass> {
        match scope {
            TIMING_SCOPE_WORLD_RASTER => Some(GpuPass::WorldRaster),
            TIMING_SCOPE_WORLD_SKY => Some(GpuPass::WorldSky),
            TIMING_SCOPE_WORLD_CLOUDS => Some(GpuPass::WorldClouds),
            TIMING_SCOPE_WORLD_WATER_MASK => Some(GpuPass::WorldWaterMask),
            TIMING_SCOPE_WORLD_OUTLINE => Some(GpuPass::WorldOutline),
            TIMING_SCOPE_WORLD_SEE_THROUGH => Some(GpuPass::WorldSeeThrough),
            TIMING_SCOPE_WORLD_ALWAYS_ON_TOP => Some(GpuPass::WorldAlwaysOnTop),
            TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH => Some(GpuPass::WorldAlwaysOnTopDepth),
            _ => None,
        }
    }

    /// Inverse of [`Self::from_timing_scope`]: the `dx12GpuTimingScope` selector for a
    /// Java-emitted pass, or `None` for a pass recorded by a native bridge site.
    pub const fn timing_scope(self) -> Option<u32> {
        match self {
            GpuPass::WorldRaster => Some(TIMING_SCOPE_WORLD_RASTER),
            GpuPass::WorldSky => Some(TIMING_SCOPE_WORLD_SKY),
            GpuPass::WorldClouds => Some(TIMING_SCOPE_WORLD_CLOUDS),
            GpuPass::WorldWaterMask => Some(TIMING_SCOPE_WORLD_WATER_MASK),
            GpuPass::WorldOutline => Some(TIMING_SCOPE_WORLD_OUTLINE),
            GpuPass::WorldSeeThrough => Some(TIMING_SCOPE_WORLD_SEE_THROUGH),
            GpuPass::WorldAlwaysOnTop => Some(TIMING_SCOPE_WORLD_ALWAYS_ON_TOP),
            GpuPass::WorldAlwaysOnTopDepth => Some(TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH),
            _ => None,
        }
    }
}

/// Decide the opt-in gate from an environment-variable value.
///
/// Pure and strict: only `Some("1")` enables timing. This is what keeps the default session free
/// of the query heap, readback buffer and per-pass branch bodies.
pub fn gpu_timing_requested_value(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Read [`GPU_TIMING_ENV`] and apply [`gpu_timing_requested_value`].
pub fn gpu_timing_requested() -> bool {
    gpu_timing_requested_value(std::env::var(GPU_TIMING_ENV).ok().as_deref())
}

/// One recorded pass span inside a capture: local query indices (`[0, query_count)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimingSpan {
    /// Pass ordinal (`GpuPass::ordinal`).
    pub pass: usize,
    /// Local index of the begin timestamp.
    pub start: u32,
    /// Local index of the end timestamp.
    pub end: u32,
}

/// What [`TimingRingCore::plan_resolve`] asks the GPU wrapper to record on the open list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvePlan {
    /// Ring slot whose readback slice receives the resolve.
    pub slot: usize,
    /// Monotonic capture sequence number.
    pub seq: u64,
    /// First query index in the timestamp heap (the slot's base index).
    pub first_heap_index: u32,
    /// Heap index of the frame-end timestamp; written with `EndQuery` right before the resolve.
    pub frame_end_heap_index: u32,
    /// Number of recorded timestamps in this capture, starting at `first_heap_index`.
    pub query_count: u32,
    /// Destination byte offset in the readback buffer.
    pub readback_offset: u64,
    /// Destination byte count in the readback buffer.
    pub readback_bytes: u64,
}

/// A completed capture handed back by [`TimingRingCore::poll`]; the wrapper reads the ticks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReapedSlot {
    /// Slot whose readback slice holds the resolved ticks (already free for a new capture).
    pub slot: usize,
    /// Monotonic capture sequence number.
    pub seq: u64,
    /// Byte offset of the slot's slice in the readback buffer.
    pub readback_offset: u64,
    /// Number of timestamps recorded, in local order `0..query_count`.
    pub query_count: u32,
    /// Recorded pass spans (local indices).
    pub spans: Vec<TimingSpan>,
}

/// Convert raw tick deltas to microseconds without guessing a missing frequency.
///
/// Returns `0.0` for a zero frequency or a zero delta. `u64` tick values are widened to `f64`
/// only for the final division, so the common 10 MHz / 100 MHz counters keep sub-microsecond
/// resolution.
pub fn ticks_to_us(ticks: u64, frequency: u64) -> f64 {
    if frequency == 0 || ticks == 0 {
        return 0.0;
    }
    (ticks as f64) * 1.0e6 / (frequency as f64)
}

/// One completed capture converted to microseconds.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameTiming {
    /// Monotonic capture sequence number (assigned when the first span began).
    pub seq: u64,
    /// First-timestamp to frame-end-timestamp span, `None` when unavailable.
    pub whole_us: Option<f64>,
    /// `(pass ordinal, summed microseconds of that pass's spans in this capture)`, ordered by
    /// ordinal; passes with no recorded span are absent.
    pub passes: Vec<(usize, f64)>,
    /// Backwards endpoints / missing ticks observed while converting this capture.
    pub anomalies: u64,
}

/// Pair the raw ticks of one completed capture into per-pass and whole-capture timings.
///
/// `ticks[i]` is the resolved timestamp for local query index `i`. Spans whose endpoint index is
/// outside `ticks` are skipped and counted as anomalies; `end < start` is clamped to zero and
/// counted as an anomaly. The whole-capture span is `ticks[query_count - 1] - ticks[0]`; the
/// frame-end timestamp is the last one recorded before `ResolveQueryData`.
pub fn summarize_reaped(reaped: &ReapedSlot, ticks: &[u64], frequency: u64) -> (FrameTiming, u64) {
    let mut anomalies = 0u64;
    let mut totals = [0.0f64; GPU_PASS_COUNT];
    let mut seen = [false; GPU_PASS_COUNT];
    let count = reaped.query_count as usize;
    for span in &reaped.spans {
        if span.pass >= GPU_PASS_COUNT {
            anomalies += 1;
            continue;
        }
        let (Some(&start), Some(&end)) =
            (ticks.get(span.start as usize), ticks.get(span.end as usize))
        else {
            anomalies += 1;
            continue;
        };
        let delta = if end >= start {
            end - start
        } else {
            anomalies += 1;
            0
        };
        totals[span.pass] += ticks_to_us(delta, frequency);
        seen[span.pass] = true;
    }
    let whole_us = if count >= 2 && ticks.len() >= count {
        let start = ticks[0];
        let end = ticks[count - 1];
        if end >= start {
            Some(ticks_to_us(end - start, frequency))
        } else {
            anomalies += 1;
            Some(0.0)
        }
    } else {
        None
    };
    let passes = (0..GPU_PASS_COUNT)
        .filter(|ordinal| seen[*ordinal])
        .map(|ordinal| (ordinal, totals[ordinal]))
        .collect();
    (
        FrameTiming {
            seq: reaped.seq,
            whole_us,
            passes,
            anomalies,
        },
        anomalies,
    )
}

/// Pure CPU state machine of the timestamp ring: slot lifetime, open spans and ordering.
///
/// It holds no D3D12 objects, so every recycling/ordering rule is unit-testable without a GPU.
#[derive(Debug)]
pub struct TimingRingCore {
    next_seq: u64,
    slots: [SlotState; TIMING_RING_SLOTS],
    active: Option<ActiveCapture>,
    dropped_no_slot: u64,
    dropped_overflow: u64,
    dropped_abandoned: u64,
    dropped_empty: u64,
    completed_total: u64,
    overlapping_begin: u64,
    pending_anomaly: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SlotState {
    Free,
    Pending {
        fence: u64,
        seq: u64,
        query_count: u32,
        spans: Vec<TimingSpan>,
    },
}

#[derive(Debug)]
struct ActiveCapture {
    slot: usize,
    key: u64,
    seq: u64,
    next_query: u32,
    open: [Option<u32>; GPU_PASS_COUNT],
    spans: Vec<TimingSpan>,
    plan: Option<ResolvePlan>,
}

impl Default for TimingRingCore {
    fn default() -> Self {
        Self::new()
    }
}

impl TimingRingCore {
    /// An empty ring with every slot free.
    pub fn new() -> Self {
        Self {
            next_seq: 1,
            slots: std::array::from_fn(|_| SlotState::Free),
            active: None,
            dropped_no_slot: 0,
            dropped_overflow: 0,
            dropped_abandoned: 0,
            dropped_empty: 0,
            completed_total: 0,
            overlapping_begin: 0,
            pending_anomaly: 0,
        }
    }

    /// Whether a capture is currently being recorded or awaits its submit.
    pub fn has_active(&self) -> bool {
        self.active.is_some()
    }

    /// Captures in flight: the active one plus every submitted slot whose fence has not been
    /// observed complete by `poll`.
    pub fn pending(&self) -> usize {
        usize::from(self.active.is_some())
            + self
                .slots
                .iter()
                .filter(|slot| matches!(slot, SlotState::Pending { .. }))
                .count()
    }

    /// Slot currently owned by `key`, when it is still recording (not yet resolved).
    pub fn active_slot_for(&self, key: u64) -> Option<usize> {
        self.active
            .as_ref()
            .filter(|capture| capture.key == key && capture.plan.is_none())
            .map(|capture| capture.slot)
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| matches!(slot, SlotState::Free))
    }

    fn start_capture(&mut self, key: u64) -> Option<usize> {
        let Some(slot) = self.free_slot() else {
            self.dropped_no_slot += 1;
            return None;
        };
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.active = Some(ActiveCapture {
            slot,
            key,
            seq,
            next_query: 0,
            open: [None; GPU_PASS_COUNT],
            spans: Vec::new(),
            plan: None,
        });
        Some(slot)
    }

    fn abort_active(&mut self, count_as_abandoned: bool) {
        if let Some(capture) = self.active.take() {
            self.slots[capture.slot] = SlotState::Free;
            if count_as_abandoned {
                self.dropped_abandoned += 1;
            }
        }
    }

    /// Start a pass span on `key`'s open list.
    ///
    /// Returns the **heap** query index the caller must write with `EndQuery(TIMESTAMP)`, or
    /// `None` when the write must be skipped: pass unknown, no free slot (capture dropped, counted
    /// in [`Self::dropped_no_slot`]), the capture was already resolved for submit, another
    /// encoder owns the active capture, or the same pass is already open on this capture.
    pub fn begin_pass(&mut self, key: u64, pass: GpuPass) -> Option<u32> {
        let ordinal = pass.ordinal();
        if ordinal >= GPU_PASS_COUNT {
            return None;
        }
        if let Some(capture) = self.active.as_ref() {
            if capture.key != key {
                if capture.plan.is_some() {
                    // The active capture already recorded its ResolveQueryData on its owner's
                    // open list. Its slot must not be reused until that list is submitted or
                    // aborted, otherwise the late resolve would overwrite the new owner's
                    // readback slice. Ignore this foreign boundary for now.
                    return None;
                }
                // A pass boundary on another encoder cannot be measured on the active capture's
                // list, and an unresolved capture on an encoder that is no longer recording
                // would otherwise disable timing for the process. Abandon it (no resolve was
                // ever recorded for it) and start a fresh capture for this encoder.
                self.abort_active(true);
            }
        }
        if self.active.is_none() {
            self.start_capture(key)?;
        }
        let capture = self.active.as_mut()?;
        if capture.plan.is_some() {
            return None;
        }
        if capture.open[ordinal].is_some() {
            // Nested begin for the same pass: keep the outer opening timestamp and do not
            // consume another query, so the span is still closed by the matching end.
            self.overlapping_begin += 1;
            return None;
        }
        if capture.next_query >= TIMING_MAX_QUERIES_PER_SLOT {
            self.dropped_overflow += 1;
            self.abort_active(false);
            return None;
        }
        let local = capture.next_query;
        capture.next_query += 1;
        capture.open[ordinal] = Some(local);
        let heap = capture.slot as u32 * TIMING_MAX_QUERIES_PER_SLOT + local;
        Some(heap)
    }

    /// Close the pass span opened by `begin_pass` for `key`.
    ///
    /// Returns the heap query index to write with `EndQuery(TIMESTAMP)`. Without a matching open
    /// span nothing is recorded and no query is consumed.
    pub fn end_pass(&mut self, key: u64, pass: GpuPass) -> Option<u32> {
        let ordinal = pass.ordinal();
        if ordinal >= GPU_PASS_COUNT {
            return None;
        }
        let capture = self.active.as_mut()?;
        if capture.key != key || capture.plan.is_some() {
            return None;
        }
        let start = capture.open[ordinal].take()?;
        if capture.next_query >= TIMING_MAX_QUERIES_PER_SLOT {
            self.dropped_overflow += 1;
            self.abort_active(false);
            return None;
        }
        let local = capture.next_query;
        capture.next_query += 1;
        capture.spans.push(TimingSpan {
            pass: ordinal,
            start,
            end: local,
        });
        let heap = capture.slot as u32 * TIMING_MAX_QUERIES_PER_SLOT + local;
        Some(heap)
    }

    /// Abandon `key`'s capture if it owns the active one (list ended/destroyed, submit failed).
    ///
    /// Returns `true` when a capture was dropped.
    pub fn abort(&mut self, key: u64) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|capture| capture.key == key)
        {
            self.abort_active(true);
            true
        } else {
            false
        }
    }

    /// Fix the query range of `key`'s capture for submission and return the resolve plan.
    ///
    /// Reserves one final timestamp (the frame end). A capture with no recorded span is dropped
    /// (`dropped_empty`) instead of resolving a query that measures nothing. A capture that has
    /// already been planned returns `None` until it is submitted or aborted.
    pub fn plan_resolve(&mut self, key: u64) -> Option<ResolvePlan> {
        let capture = self.active.as_mut()?;
        if capture.key != key || capture.plan.is_some() {
            return None;
        }
        if capture.spans.is_empty() {
            self.dropped_empty += 1;
            self.abort_active(false);
            return None;
        }
        if capture.next_query >= TIMING_MAX_QUERIES_PER_SLOT {
            self.dropped_overflow += 1;
            self.abort_active(false);
            return None;
        }
        let frame_end_local = capture.next_query;
        capture.next_query += 1;
        let slot = capture.slot;
        let query_count = capture.next_query;
        let plan = ResolvePlan {
            slot,
            seq: capture.seq,
            first_heap_index: slot as u32 * TIMING_MAX_QUERIES_PER_SLOT,
            frame_end_heap_index: slot as u32 * TIMING_MAX_QUERIES_PER_SLOT + frame_end_local,
            query_count,
            readback_offset: slot as u64
                * u64::from(TIMING_MAX_QUERIES_PER_SLOT)
                * TIMING_BYTES_PER_QUERY,
            readback_bytes: u64::from(query_count) * TIMING_BYTES_PER_QUERY,
        };
        capture.plan = Some(plan.clone());
        Some(plan)
    }

    /// Mark `key`'s resolved capture as submitted with `fence`; its slot stays pending until
    /// [`Self::poll`] observes that fence complete.
    ///
    /// Returns `false` when there is no planned capture for `key` (nothing to wait for).
    pub fn on_submitted(&mut self, key: u64, fence: u64) -> bool {
        let Some(capture) = self.active.as_ref() else {
            return false;
        };
        if capture.key != key {
            return false;
        }
        let Some(plan) = capture.plan.as_ref() else {
            // The list was submitted without a resolve: the slot must not leak.
            self.abort_active(true);
            return false;
        };
        let slot = capture.slot;
        let seq = capture.seq;
        let expected = plan.seq;
        debug_assert_eq!(seq, expected);
        let query_count = plan.query_count;
        let spans = capture.spans.clone();
        self.slots[slot] = SlotState::Pending {
            fence,
            seq,
            query_count,
            spans,
        };
        self.active = None;
        true
    }

    /// Non-blocking reap: return every submitted capture whose fence value is `<= completed_fence`
    /// in sequence order and free its slot.
    ///
    /// The caller must copy the slot's readback data before recording another capture; `poll` in
    /// [`GpuPassTimers`] does exactly that before returning to any caller that could start one.
    pub fn poll(&mut self, completed_fence: u64) -> Vec<ReapedSlot> {
        let mut reaped = Vec::new();
        for slot in 0..TIMING_RING_SLOTS {
            if let SlotState::Pending {
                fence,
                seq,
                query_count,
                spans,
            } = &self.slots[slot]
            {
                if *fence <= completed_fence {
                    let (fence, seq, query_count, spans) =
                        (*fence, *seq, *query_count, spans.clone());
                    let _ = fence;
                    self.slots[slot] = SlotState::Free;
                    reaped.push(ReapedSlot {
                        slot,
                        seq,
                        readback_offset: slot as u64
                            * u64::from(TIMING_MAX_QUERIES_PER_SLOT)
                            * TIMING_BYTES_PER_QUERY,
                        query_count,
                        spans,
                    });
                }
            }
        }
        reaped.sort_by_key(|item| item.seq);
        self.completed_total = self.completed_total.saturating_add(reaped.len() as u64);
        reaped
    }
}

/// Header fields of one `gpuTiming v1` report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimingHeader {
    /// Queue timestamp frequency in Hz (0 = unavailable; values convert to zero).
    pub frequency: u64,
    /// Total completed captures reaped since the session started.
    pub frames: u64,
    /// Captures dropped because every slot was still in flight.
    pub dropped_no_slot: u64,
    /// Captures dropped because they ran out of query indices.
    pub dropped_overflow: u64,
    /// Captures aborted because their list ended without submit, was destroyed or failed.
    pub dropped_abandoned: u64,
    /// Submits that carried no recorded span.
    pub dropped_empty: u64,
    /// Captures currently recording or awaiting completion.
    pub pending: usize,
    /// Backwards/missing timestamp endpoints observed across all reaped captures.
    pub anomalies: u64,
    /// Completed frames dropped from the report queue before the bench drained it.
    pub report_dropped: u64,
}

/// Render the text report drained by `dx12GpuTimingPoll`.
///
/// Format (stable, line-oriented, spaces between tokens):
///
/// ```text
/// gpuTiming v1 enabled=1 freq=<hz> slots=8 max_queries=128 frames=<n> ... pending=<n>
/// f seq=<n> full_us=<us> rt_shadow_us=<us> path_trace_us=<us> ...
/// ```
///
/// Only passes recorded on that capture appear on its `f` line. Missing passes are absent, not
/// zero. All `_us` values are microseconds with three decimals.
pub fn format_report(header: &TimingHeader, frames: &[FrameTiming]) -> String {
    let mut out = String::with_capacity(96 + frames.len() * 96);
    let _ = writeln!(
        out,
        "{TIMING_REPORT_HEADER} enabled=1 freq={} slots={} max_queries={} frames={} \
         dropped_no_slot={} dropped_overflow={} dropped_abandoned={} dropped_empty={} \
         pending={} anomalies={} report_dropped={}",
        header.frequency,
        TIMING_RING_SLOTS,
        TIMING_MAX_QUERIES_PER_SLOT,
        header.frames,
        header.dropped_no_slot,
        header.dropped_overflow,
        header.dropped_abandoned,
        header.dropped_empty,
        header.pending,
        header.anomalies,
        header.report_dropped
    );
    for frame in frames {
        let _ = write!(out, "f seq={}", frame.seq);
        if let Some(us) = frame.whole_us {
            let _ = write!(out, " full_us={us:.3}");
        }
        for (ordinal, us) in &frame.passes {
            if let Some(label) = GPU_PASS_LABELS.get(*ordinal) {
                let _ = write!(out, " {label}_us={us:.3}");
            }
        }
        out.push('\n');
    }
    out
}

/// Typed failure of [`GpuPassTimers::create`]; timing is diagnostic and never fatal to a session.
#[derive(Debug, Error)]
pub enum TimingError {
    /// `CreateQueryHeap(D3D12_QUERY_HEAP_TYPE_TIMESTAMP)` failed.
    #[error("CreateQueryHeap(timestamp) failed: {0}")]
    Heap(GpuError),
    /// The readback buffer could not be described or created.
    #[error("timestamp readback buffer failed: {0}")]
    Readback(String),
}

/// The async timestamp ring: one timestamp heap, one readback buffer and the CPU ring state.
pub struct GpuPassTimers {
    heap: ID3D12QueryHeap,
    readback: Buffer,
    frequency: u64,
    core: TimingRingCore,
    frames: VecDeque<FrameTiming>,
    anomalies: u64,
    report_dropped: u64,
    read_errors: u64,
}

impl GpuPassTimers {
    /// Create the timestamp heap and its READBACK buffer on `device`.
    ///
    /// The heap has [`TIMING_HEAP_QUERIES`] slots (one contiguous range per ring slot) and the
    /// readback buffer is the matching `TIMING_HEAP_QUERIES * 8` bytes.
    pub fn create(device: &Device) -> Result<Self, TimingError> {
        let description = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: TIMING_HEAP_QUERIES,
            NodeMask: 0,
        };
        let mut heap: Option<ID3D12QueryHeap> = None;
        // SAFETY: the descriptor outlives the call, `heap` is a valid out-parameter and the
        // device is live; the returned interface is owned by `self` afterwards.
        unsafe { device.raw_device().CreateQueryHeap(&description, &mut heap) }.map_err(
            |error| TimingError::Heap(GpuError::hresult("CreateQueryHeap(timestamp)", &error)),
        )?;
        let heap = heap.ok_or(TimingError::Heap(GpuError::DeviceMissing))?;
        let bytes = u64::from(TIMING_HEAP_QUERIES) * TIMING_BYTES_PER_QUERY;
        let buffer_description = BufferDescription::for_buffer(1, bytes)
            .map_err(|error| TimingError::Readback(error.to_string()))?;
        let readback = Buffer::create(device, BufferUsage::READBACK, buffer_description)
            .map_err(|error| TimingError::Readback(error.to_string()))?;
        let frequency = device.timestamp_frequency();
        let timers = Self {
            heap,
            readback,
            frequency,
            core: TimingRingCore::new(),
            frames: VecDeque::new(),
            anomalies: 0,
            report_dropped: 0,
            read_errors: 0,
        };
        diag!(
            Level::Info,
            "[dx12-gpu] gpu timing ring created: {}",
            timers.summary()
        );
        counter!("gpu.timing.ring.created").inc();
        Ok(timers)
    }

    /// One-line identity for the session evidence line.
    pub fn summary(&self) -> String {
        format!(
            "heap=timestamp count={} slots={} queries_per_slot={} readback={}B freq={}Hz",
            TIMING_HEAP_QUERIES,
            TIMING_RING_SLOTS,
            TIMING_MAX_QUERIES_PER_SLOT,
            u64::from(TIMING_HEAP_QUERIES) * TIMING_BYTES_PER_QUERY,
            self.frequency
        )
    }

    /// Queue timestamp frequency (ticks per second) copied from the direct queue.
    pub fn frequency(&self) -> u64 {
        self.frequency
    }

    /// Number of captures currently recording or awaiting completion.
    pub fn pending(&self) -> usize {
        self.core.pending()
    }

    /// Whether `key` owns the capture currently being recorded.
    pub fn is_recording(&self, key: u64) -> bool {
        self.core.active_slot_for(key).is_some()
    }

    /// Record the pass-open timestamp on `context`'s open list. `key` identifies the encoder.
    ///
    /// Returns `true` when a timestamp was recorded. Never submits or waits.
    pub fn begin_pass(
        &mut self,
        _device: &Device,
        context: &mut CommandContext,
        key: u64,
        pass: GpuPass,
    ) -> bool {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            drop(guard);
            self.core.abort(key);
            return false;
        };
        let list = list.clone();
        drop(guard);
        let Some(heap_index) = self.core.begin_pass(key, pass) else {
            return false;
        };
        if !self.write_timestamp(&list, heap_index) {
            self.core.abort(key);
            return false;
        }
        true
    }

    /// Record the pass-close timestamp on `context`'s open list. `key` identifies the encoder.
    pub fn end_pass(&mut self, context: &mut CommandContext, key: u64, pass: GpuPass) -> bool {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            drop(guard);
            self.core.abort(key);
            return false;
        };
        let list = list.clone();
        drop(guard);
        let Some(heap_index) = self.core.end_pass(key, pass) else {
            return false;
        };
        if !self.write_timestamp(&list, heap_index) {
            self.core.abort(key);
            return false;
        }
        true
    }

    /// Record a pass span directly on an already-obtained raw list.
    ///
    /// Used where the caller already holds a [`ForeignDispatch`] guard across the provider call
    /// (the FSR 4 upscale path), so no second guard is entered while the first is alive.
    pub fn begin_pass_on_list(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        key: u64,
        pass: GpuPass,
    ) -> bool {
        let Some(heap_index) = self.core.begin_pass(key, pass) else {
            return false;
        };
        if !self.write_timestamp(list, heap_index) {
            self.core.abort(key);
            return false;
        }
        true
    }

    /// Close a pass span on an already-obtained raw list (see [`Self::begin_pass_on_list`]).
    pub fn end_pass_on_list(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        key: u64,
        pass: GpuPass,
    ) -> bool {
        let Some(heap_index) = self.core.end_pass(key, pass) else {
            return false;
        };
        if !self.write_timestamp(list, heap_index) {
            self.core.abort(key);
            return false;
        }
        true
    }

    /// Record `EndQuery(TIMESTAMP)` at the heap index. `list` is open by the caller's contract.
    fn write_timestamp(&self, list: &ID3D12GraphicsCommandList, heap_index: u32) -> bool {
        if heap_index >= TIMING_HEAP_QUERIES {
            return false;
        }
        // SAFETY: the list is open, the heap is live and sized `TIMING_HEAP_QUERIES`, and
        // `heap_index` was range-checked above. `EndQuery` copies no ownership of the heap.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, heap_index) };
        counter!("gpu.timing.timestamp").inc();
        true
    }

    /// Before the encoder closes and executes its list: record the frame-end timestamp and one
    /// `ResolveQueryData` for this capture on the **same open list**.
    ///
    /// Returns `true` when a capture for `key` was planned and recorded; the caller must then
    /// report the submit result through [`Self::on_submitted`] or [`Self::abort_capture`].
    /// Returns `false` when `key` owns no capture (nothing recorded).
    pub fn resolve_before_submit(&mut self, context: &mut CommandContext, key: u64) -> bool {
        if self.core.active_slot_for(key).is_none() {
            return false;
        }
        let Some(plan) = self.core.plan_resolve(key) else {
            return false;
        };
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            drop(guard);
            self.core.abort(key);
            return false;
        };
        let list = list.clone();
        drop(guard);
        if !self.write_timestamp(&list, plan.frame_end_heap_index) {
            self.core.abort(key);
            return false;
        }
        // SAFETY: the list is open; the heap range `first_heap_index..+query_count` was reserved
        // by the core for this slot, the destination is the live READBACK buffer at the slot's
        // 8-byte-aligned slice offset and `query_count * 8` bytes fit that slice.
        unsafe {
            list.ResolveQueryData(
                &self.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                plan.first_heap_index,
                plan.query_count,
                self.readback.raw(),
                plan.readback_offset,
            )
        };
        counter!("gpu.timing.resolve_recorded").inc();
        true
    }

    /// Report the submitted fence value for `key`'s resolved capture.
    pub fn on_submitted(&mut self, key: u64, fence_value: u64) -> bool {
        self.core.on_submitted(key, fence_value)
    }

    /// Drop `key`'s capture if it still owns one (list ended without submit, destroy, submit
    /// failure). No readback or query state is touched.
    pub fn abort_capture(&mut self, key: u64) -> bool {
        self.core.abort(key)
    }

    /// Non-blocking completion poll: reap every submitted capture whose fence has completed,
    /// copy its resolved ticks out of the readback slice and queue one [`FrameTiming`].
    ///
    /// Uses only `GetCompletedValue`; it never waits, submits or idles the device.
    pub fn poll(&mut self, device: &Device) {
        let completed = device.fence().get_completed();
        let items = self.core.poll(completed);
        if items.is_empty() {
            return;
        }
        let reaped_count = items.len() as u64;
        for item in items {
            let bytes = u64::from(item.query_count) * TIMING_BYTES_PER_QUERY;
            let ticks: Vec<u64> = if bytes == 0 {
                Vec::new()
            } else {
                let mapped = self
                    .readback
                    .map(MapAccess::Read, item.readback_offset, bytes)
                    .map(|range| {
                        range
                            .as_slice()
                            .chunks_exact(TIMING_BYTES_PER_QUERY as usize)
                            .map(|chunk| {
                                let mut word = [0u8; TIMING_BYTES_PER_QUERY as usize];
                                word.copy_from_slice(chunk);
                                u64::from_le_bytes(word)
                            })
                            .collect::<Vec<u64>>()
                    });
                let ticks = match mapped {
                    Ok(ticks) => ticks,
                    Err(error) => {
                        self.read_errors += 1;
                        diag!(
                            Level::Warn,
                            "[dx12-gpu] gpu timing readback map failed seq={}: {error}",
                            item.seq
                        );
                        Vec::new()
                    }
                };
                self.readback.unmap();
                ticks
            };
            let (frame, anomalies) = summarize_reaped(&item, &ticks, self.frequency);
            self.anomalies = self.anomalies.saturating_add(anomalies);
            self.frames.push_back(frame);
            if self.frames.len() > TIMING_MAX_QUEUED_REPORTS {
                self.frames.pop_front();
                self.report_dropped += 1;
            }
        }
        counter!("gpu.timing.completed").add(reaped_count);
    }

    /// Header snapshot for the next report.
    pub fn header(&self) -> TimingHeader {
        TimingHeader {
            frequency: self.frequency,
            frames: self.core.completed_total,
            dropped_no_slot: self.core.dropped_no_slot,
            dropped_overflow: self.core.dropped_overflow,
            dropped_abandoned: self.core.dropped_abandoned,
            dropped_empty: self.core.dropped_empty,
            pending: self.core.pending(),
            anomalies: self.anomalies,
            report_dropped: self.report_dropped,
        }
    }

    /// Drain every completed capture queued since the previous call as `gpuTiming v1` text.
    pub fn drain_report(&mut self) -> String {
        let header = self.header();
        let frames: Vec<FrameTiming> = self.frames.drain(..).collect();
        format_report(&header, &frames)
    }

    /// Captures dropped by the ring since creation (all reasons), for diagnostics/tests.
    pub fn dropped_total(&self) -> u64 {
        self.core.dropped_no_slot
            + self.core.dropped_overflow
            + self.core.dropped_abandoned
            + self.core.dropped_empty
    }

    /// Readback map failures observed while polling.
    pub fn read_errors(&self) -> u64 {
        self.read_errors
    }
}

impl std::fmt::Debug for GpuPassTimers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuPassTimers")
            .field("frequency", &self.frequency)
            .field("pending", &self.core.pending())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit_one(core: &mut TimingRingCore, key: u64, fence: u64) -> ResolvePlan {
        let begin = core.begin_pass(key, GpuPass::RtShadow).expect("begin");
        let end = core.end_pass(key, GpuPass::RtShadow).expect("end");
        assert_eq!(end, begin + 1);
        let plan = core.plan_resolve(key).expect("plan");
        assert!(core.on_submitted(key, fence));
        plan
    }

    #[test]
    fn env_gate_is_strict_and_default_off() {
        assert!(gpu_timing_requested_value(Some("1")));
        assert!(!gpu_timing_requested_value(None));
        assert!(!gpu_timing_requested_value(Some("0")));
        assert!(!gpu_timing_requested_value(Some("true")));
        assert!(!gpu_timing_requested_value(Some(" 1")));
        assert!(!gpu_timing_requested_value(Some("1\n")));
        assert!(!gpu_timing_requested_value(Some("")));
    }

    #[test]
    fn idle_core_does_no_work_on_stray_end_or_abort() {
        let mut core = TimingRingCore::new();
        assert_eq!(core.end_pass(7, GpuPass::PathTrace), None);
        assert!(!core.abort(7));
        assert_eq!(core.plan_resolve(7), None);
        assert!(core.poll(u64::MAX).is_empty());
        assert_eq!(core.pending(), 0);
        assert_eq!(core.dropped_no_slot, 0);
        assert_eq!(core.dropped_abandoned, 0);
        assert_eq!(core.dropped_empty, 0);
        // The first real capture still gets sequence 1: stray calls consumed nothing.
        let plan = submit_one(&mut core, 3, 1);
        assert_eq!(plan.seq, 1);
    }

    #[test]
    fn ring_recycles_slots_only_after_completed_fence() {
        let mut core = TimingRingCore::new();
        for i in 0..TIMING_RING_SLOTS as u64 {
            let plan = submit_one(&mut core, 11, i + 1);
            assert_eq!(plan.slot, i as usize);
            assert_eq!(
                plan.first_heap_index,
                i as u32 * TIMING_MAX_QUERIES_PER_SLOT
            );
            assert_eq!(plan.query_count, 3); // begin, end, frame end
        }
        assert_eq!(core.pending(), TIMING_RING_SLOTS);
        // Every slot is in flight: a new capture is dropped, never allowed to overwrite one.
        assert_eq!(core.begin_pass(11, GpuPass::PathTrace), None);
        assert_eq!(core.dropped_no_slot, 1);
        assert!(!core.has_active());

        // Polling before any fence completes frees nothing.
        assert!(core.poll(0).is_empty());
        assert_eq!(core.pending(), TIMING_RING_SLOTS);

        // Fences 1..=7 complete: slots 0..=6 come back in sequence order, slot 7 stays pending.
        let reaped = core.poll(7);
        assert_eq!(reaped.len(), TIMING_RING_SLOTS - 1);
        assert!(reaped.windows(2).all(|w| w[0].seq < w[1].seq));
        assert_eq!(core.pending(), 1);
        // Slot 0 is free again and the next capture reuses it with the next sequence number.
        let reuse = submit_one(&mut core, 12, 9);
        assert_eq!(reuse.slot, 0);
        assert_eq!(reuse.seq, TIMING_RING_SLOTS as u64 + 1);
        assert_eq!(reuse.query_count, 3);

        // The last original slot completes at its fence value.
        let tail = core.poll(8);
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].slot, TIMING_RING_SLOTS - 1);
        assert_eq!(tail[0].seq, TIMING_RING_SLOTS as u64);
    }

    #[test]
    fn completed_captures_are_reaped_in_sequence_order_across_fences() {
        let mut core = TimingRingCore::new();
        // Submit four captures out of slot order by freeing and reusing slot 1.
        submit_one(&mut core, 1, 10); // seq 1, slot 0, fence 10
        submit_one(&mut core, 1, 40); // seq 2, slot 1, fence 40
        submit_one(&mut core, 1, 20); // seq 3, slot 2, fence 20
        submit_one(&mut core, 1, 30); // seq 4, slot 3, fence 30
        let reaped = core.poll(25);
        let seqs: Vec<u64> = reaped.iter().map(|item| item.seq).collect();
        assert_eq!(seqs, vec![1, 3]);
        let rest: Vec<u64> = core.poll(40).iter().map(|item| item.seq).collect();
        assert_eq!(rest, vec![2, 4]);
    }

    #[test]
    fn end_without_begin_consumes_no_query_and_keeps_indices_contiguous() {
        let mut core = TimingRingCore::new();
        let begin = core.begin_pass(5, GpuPass::PathTrace).expect("begin");
        assert_eq!(begin, 0);
        assert_eq!(core.end_pass(5, GpuPass::PathTraceRr), None);
        assert_eq!(core.end_pass(6, GpuPass::PathTrace), None);
        assert!(core.has_active());
        let end = core.end_pass(5, GpuPass::PathTrace).expect("end");
        assert_eq!(end, 1);
        // Nested begin for the same pass keeps the outer opening timestamp.
        let begin = core.begin_pass(5, GpuPass::PathTrace).expect("begin");
        assert_eq!(begin, 2);
        assert_eq!(core.begin_pass(5, GpuPass::PathTrace), None);
        let end = core.end_pass(5, GpuPass::PathTrace).expect("end");
        assert_eq!(end, 3);
        let plan = core.plan_resolve(5).expect("plan");
        assert_eq!(plan.query_count, 5);
        assert_eq!(plan.frame_end_heap_index, 4);
        let meta = core.active.as_ref().expect("active");
        assert_eq!(meta.slot, 0);
        assert_eq!(
            meta.spans,
            vec![
                TimingSpan {
                    pass: GpuPass::PathTrace.ordinal(),
                    start: 0,
                    end: 1
                },
                TimingSpan {
                    pass: GpuPass::PathTrace.ordinal(),
                    start: 2,
                    end: 3
                }
            ]
        );
    }

    #[test]
    fn abort_and_empty_captures_never_resolve_or_leak_a_slot() {
        let mut core = TimingRingCore::new();
        let _ = core.begin_pass(9, GpuPass::FsrUpscale).expect("begin");
        assert!(!core.abort(8), "another encoder cannot abort this capture");
        assert!(core.abort(9));
        assert_eq!(core.dropped_abandoned, 1);
        assert!(!core.has_active());
        assert_eq!(core.pending(), 0);

        // A capture with no span is dropped at resolve time and frees its slot.
        let plan = core.plan_resolve(9);
        assert!(plan.is_none());
        assert_eq!(
            core.dropped_empty, 0,
            "nothing recorded: no capture started"
        );
        assert!(!core.on_submitted(9, 1));

        // After the aborts all eight slots are usable again.
        for i in 0..TIMING_RING_SLOTS as u64 {
            submit_one(&mut core, 9, 100 + i);
        }
        assert_eq!(core.pending(), TIMING_RING_SLOTS);
        assert_eq!(core.poll(107).len(), TIMING_RING_SLOTS);
    }

    #[test]
    fn nested_begin_without_end_still_completes_its_span() {
        let mut core = TimingRingCore::new();
        assert_eq!(core.begin_pass(1, GpuPass::RtShadow), Some(0));
        assert_eq!(core.begin_pass(1, GpuPass::RtShadow), None);
        assert_eq!(core.end_pass(1, GpuPass::RtShadow), Some(1));
        let plan = core.plan_resolve(1).expect("plan");
        assert_eq!(plan.query_count, 3);
        let meta = core.active.as_ref().expect("active");
        assert_eq!(meta.slot, plan.slot);
        assert_eq!(meta.spans.len(), 1);
        assert_eq!(
            meta.spans[0],
            TimingSpan {
                pass: GpuPass::RtShadow.ordinal(),
                start: 0,
                end: 1,
            }
        );
    }

    #[test]
    fn overflow_drops_the_whole_capture_instead_of_resolving_a_partial_query_range() {
        let mut core = TimingRingCore::new();
        let mut last = None;
        for _ in 0..(TIMING_MAX_QUERIES_PER_SLOT / 2 + 1) {
            last = core.begin_pass(4, GpuPass::RtShadow);
            if last.is_none() {
                break;
            }
            let _ = core.end_pass(4, GpuPass::RtShadow);
        }
        assert_eq!(last, None);
        assert_eq!(core.dropped_overflow, 1);
        assert!(!core.has_active());
        assert_eq!(core.plan_resolve(4), None);
        assert_eq!(core.pending(), 0);
        // Slot 0 was released by the overflow abort and is reusable.
        let begin = core
            .begin_pass(4, GpuPass::RtShadow)
            .expect("fresh capture");
        assert_eq!(begin, 0);
    }

    #[test]
    fn pass_on_another_encoder_abandons_only_an_unresolved_capture() {
        let mut core = TimingRingCore::new();
        // Encoder 1 opens a capture but never submits it.
        assert_eq!(core.begin_pass(1, GpuPass::RtShadow), Some(0));
        assert_eq!(core.end_pass(1, GpuPass::RtShadow), Some(1));
        // Encoder 2's first pass takes the ring over; encoder 1 no longer owns the capture, so
        // its later begin/end/resolve calls are ignored instead of resolving a foreign list.
        assert_eq!(core.begin_pass(2, GpuPass::PathTrace), Some(0));
        assert_eq!(core.dropped_abandoned, 1);
        assert_eq!(core.end_pass(1, GpuPass::PathTrace), None);
        assert_eq!(core.plan_resolve(1), None);
        assert_eq!(core.end_pass(2, GpuPass::PathTrace), Some(1));
        let plan = core.plan_resolve(2).expect("plan for encoder 2");
        assert_eq!(plan.query_count, 3);
        assert_eq!(plan.seq, 2);
        assert!(core.on_submitted(2, 7));

        // A planned capture has already recorded its ResolveQueryData on its owner's list and
        // must not be stolen: its slot may not be reused before that submission is resolved.
        let slot_one_base = TIMING_MAX_QUERIES_PER_SLOT;
        assert_eq!(core.begin_pass(3, GpuPass::RtRadiance), Some(slot_one_base));
        assert_eq!(
            core.end_pass(3, GpuPass::RtRadiance),
            Some(slot_one_base + 1)
        );
        let plan3 = core.plan_resolve(3).expect("plan for encoder 3");
        assert_eq!(plan3.slot, 1);
        assert_eq!(core.begin_pass(4, GpuPass::PathTrace), None);
        assert_eq!(
            core.dropped_abandoned, 1,
            "planned capture was not abandoned"
        );
        assert!(core.on_submitted(3, 8));
        let reaped = core.poll(8);
        assert_eq!(
            reaped.iter().map(|item| item.seq).collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(reaped[1].query_count, 3);
        assert_eq!(reaped[1].spans.len(), 1);
    }

    #[test]
    fn ticks_convert_with_the_queue_frequency_and_monotonic_clamp() {
        assert_eq!(ticks_to_us(0, 10_000_000), 0.0);
        assert_eq!(
            ticks_to_us(1234, 0),
            0.0,
            "missing frequency must not guess"
        );
        // 10 MHz => 100 ns per tick; 2,500 ticks => 250 microseconds.
        let us = ticks_to_us(2_500, 10_000_000);
        assert!((us - 250.0).abs() < 1.0e-9);

        // 10 MHz counter (100 ns per tick), spans: A = 100..350 ticks (25 us), B = 500..505
        // ticks (0.5 us), frame end at index 5 = 1000 ticks => whole 90 us.
        let reaped = ReapedSlot {
            slot: 2,
            seq: 7,
            readback_offset: 2 * u64::from(TIMING_MAX_QUERIES_PER_SLOT) * 8,
            query_count: 6,
            spans: vec![
                TimingSpan {
                    pass: GpuPass::RtShadow.ordinal(),
                    start: 0,
                    end: 1,
                },
                TimingSpan {
                    pass: GpuPass::PathTrace.ordinal(),
                    start: 2,
                    end: 3,
                },
                TimingSpan {
                    pass: GpuPass::PathTrace.ordinal(),
                    start: 4,
                    end: 5,
                },
            ],
        };
        let ticks = [100u64, 350, 500, 505, 600, 1000, 0];
        let (frame, anomalies) = summarize_reaped(&reaped, &ticks, 10_000_000);
        assert_eq!(anomalies, 0);
        assert_eq!(frame.seq, 7);
        assert_eq!(frame.passes.len(), 2);
        assert_eq!(frame.passes[0].0, GpuPass::RtShadow.ordinal());
        assert!((frame.passes[0].1 - 25.0).abs() < 1.0e-9);
        assert_eq!(frame.passes[1].0, GpuPass::PathTrace.ordinal());
        // Two spans of the same pass in one capture are summed: 0.5 us + 40 us.
        assert!((frame.passes[1].1 - 40.5).abs() < 1.0e-9);
        assert!((frame.whole_us.expect("whole") - 90.0).abs() < 1.0e-9);
        assert_eq!(frame.anomalies, 0);

        // Backwards endpoints clamp to zero and are counted, never wrap to a huge duration.
        let backwards = ReapedSlot {
            query_count: 3,
            spans: vec![TimingSpan {
                pass: GpuPass::FsrUpscale.ordinal(),
                start: 0,
                end: 1,
            }],
            ..reaped.clone()
        };
        let (frame, anomalies) = summarize_reaped(&backwards, &[9000, 100, 5000], 10_000_000);
        // One anomaly for the backwards pass span and one for the backwards whole-capture span
        // (ticks[2] < ticks[0]).
        assert_eq!(anomalies, 2);
        assert_eq!(frame.passes[0].1, 0.0);
        assert_eq!(frame.anomalies, 2);
        assert_eq!(frame.whole_us, Some(0.0));

        // Missing ticks (map failed) never panic and report no whole span.
        let (frame, anomalies) = summarize_reaped(&backwards, &[], 10_000_000);
        assert_eq!(anomalies, 1);
        assert!(frame.passes.is_empty());
        assert_eq!(frame.whole_us, None);
    }

    #[test]
    fn report_format_is_self_describing_and_omits_absent_passes() {
        let header = TimingHeader {
            frequency: 10_000_000,
            frames: 12,
            dropped_no_slot: 1,
            dropped_overflow: 2,
            dropped_abandoned: 3,
            dropped_empty: 4,
            pending: 5,
            anomalies: 6,
            report_dropped: 7,
        };
        let frames = vec![
            FrameTiming {
                seq: 10,
                whole_us: Some(1234.5),
                passes: vec![
                    (GpuPass::RtShadow.ordinal(), 12.25),
                    (GpuPass::PathTrace.ordinal(), 900.0),
                ],
                anomalies: 0,
            },
            FrameTiming {
                seq: 11,
                whole_us: Some(3.5),
                passes: vec![(GpuPass::FsrUpscale.ordinal(), 0.125)],
                anomalies: 0,
            },
        ];
        let text = format_report(&header, &frames);
        let mut lines = text.lines();
        let head = lines.next().expect("header");
        assert!(head.starts_with("gpuTiming v1 enabled=1 "));
        assert!(head.contains("freq=10000000 "));
        assert!(head.contains("slots=8 "));
        assert!(head.contains("max_queries=128 "));
        assert!(head.contains("frames=12 "));
        assert!(head.contains("dropped_no_slot=1 "));
        assert!(head.contains("dropped_overflow=2 "));
        assert!(head.contains("dropped_abandoned=3 "));
        assert!(head.contains("dropped_empty=4 "));
        assert!(head.contains("pending=5 "));
        assert!(head.contains("anomalies=6 "));
        assert!(head.contains("report_dropped=7"));
        let first = lines.next().expect("first frame");
        assert_eq!(
            first,
            "f seq=10 full_us=1234.500 rt_shadow_us=12.250 path_trace_us=900.000"
        );
        assert!(!first.contains("fsr_upscale"));
        let second = lines.next().expect("second frame");
        assert_eq!(second, "f seq=11 full_us=3.500 fsr_upscale_us=0.125");
        assert!(lines.next().is_none());
        assert_eq!(
            format_report(&TimingHeader::default(), &[]),
            "gpuTiming v1 enabled=1 freq=0 slots=8 max_queries=128 frames=0 \
             dropped_no_slot=0 dropped_overflow=0 dropped_abandoned=0 dropped_empty=0 \
             pending=0 anomalies=0 report_dropped=0\n"
        );
        assert_eq!(TIMING_DISABLED_REPORT, "gpuTiming v1 enabled=0\n");
    }

    #[test]
    fn report_labels_cover_every_pass_once() {
        let mut seen = std::collections::HashSet::new();
        for pass in GpuPass::ALL {
            let ordinal = pass.ordinal();
            assert!(ordinal < GPU_PASS_COUNT);
            assert_eq!(GPU_PASS_LABELS[ordinal], pass.label());
            assert!(seen.insert(pass.label()));
        }
        assert_eq!(seen.len(), GPU_PASS_COUNT);
    }

    #[test]
    fn pass_labels_keep_the_landed_order_and_fit_the_timestamp_budget() {
        // The first slice's labels (and therefore its ordinals) are stable ABI for existing
        // gpuPassMs consumers: never rename or reorder them when extending coverage.
        assert_eq!(
            &GPU_PASS_LABELS[..7],
            &[
                "rt_shadow",
                "rt_radiance",
                "rt_reflections",
                "path_trace",
                "path_trace_rr",
                "path_trace_rr_copy",
                "fsr_upscale",
            ]
        );
        assert_eq!(
            GPU_PASS_LABELS,
            [
                "rt_shadow",
                "rt_radiance",
                "rt_reflections",
                "path_trace",
                "path_trace_rr",
                "path_trace_rr_copy",
                "fsr_upscale",
                "gbuffer",
                "rt_denoise",
                "hand_denoise",
                "nrc_update",
                "present_blit",
                "hud_composite",
                "fg_prepare",
                "rt_build",
                "world_raster",
                "world_sky",
                "world_clouds",
                "world_water_mask",
                "world_outline",
                "world_see_through",
                "world_always_on_top",
                "world_always_on_top_depth",
            ]
        );
        assert_eq!(GPU_PASS_LABELS.len(), GPU_PASS_COUNT);
        assert_eq!(GpuPass::ALL.len(), GPU_PASS_COUNT);
        // One frame-end timestamp plus at least two spans of every label must fit inside the
        // capture slot; the ring still drops any capture that overruns at runtime.
        assert!(GPU_PASS_COUNT * 4 + 1 <= TIMING_MAX_QUERIES_PER_SLOT as usize);
        assert_eq!(GPU_PASS_COUNT * 4 + 1, 93);
    }

    #[test]
    fn timing_scope_selectors_are_explicit_and_world_pass_labels_are_appended() {
        assert_eq!(TIMING_SCOPE_WORLD_RASTER, 1);
        let selectors = [
            (
                TIMING_SCOPE_WORLD_RASTER,
                GpuPass::WorldRaster,
                15,
                "world_raster",
            ),
            (TIMING_SCOPE_WORLD_SKY, GpuPass::WorldSky, 16, "world_sky"),
            (
                TIMING_SCOPE_WORLD_CLOUDS,
                GpuPass::WorldClouds,
                17,
                "world_clouds",
            ),
            (
                TIMING_SCOPE_WORLD_WATER_MASK,
                GpuPass::WorldWaterMask,
                18,
                "world_water_mask",
            ),
            (
                TIMING_SCOPE_WORLD_OUTLINE,
                GpuPass::WorldOutline,
                19,
                "world_outline",
            ),
            (
                TIMING_SCOPE_WORLD_SEE_THROUGH,
                GpuPass::WorldSeeThrough,
                20,
                "world_see_through",
            ),
            (
                TIMING_SCOPE_WORLD_ALWAYS_ON_TOP,
                GpuPass::WorldAlwaysOnTop,
                21,
                "world_always_on_top",
            ),
            (
                TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH,
                GpuPass::WorldAlwaysOnTopDepth,
                22,
                "world_always_on_top_depth",
            ),
        ];
        for (index, (scope, pass, ordinal, label)) in selectors.into_iter().enumerate() {
            assert_eq!(
                scope,
                index as u32 + 1,
                "selector ids are contiguous from 1"
            );
            assert_eq!(GpuPass::from_timing_scope(scope), Some(pass));
            assert_eq!(pass.timing_scope(), Some(scope));
            assert_eq!(pass.ordinal(), ordinal);
            assert_eq!(pass.label(), label);
        }
        // Zero and unknown ids are ignored rather than mapped to an arbitrary pass.
        assert_eq!(GpuPass::from_timing_scope(0), None);
        assert_eq!(GpuPass::from_timing_scope(9), None);
        assert_eq!(GpuPass::from_timing_scope(u32::MAX), None);
        // Only the Java-emitted scopes have a timing selector; native bridge labels do not.
        for pass in GpuPass::ALL.into_iter().take(15) {
            assert_eq!(pass.timing_scope(), None);
        }
        // New labels are appended after every landed label so existing ordinals and report token
        // order stay stable for gpuPassMs consumers.
        assert_eq!(GPU_PASS_LABELS.last(), Some(&"world_always_on_top_depth"));
    }

    #[test]
    fn world_raster_report_row_is_bounded_and_ordered_after_landed_labels() {
        let mut core = TimingRingCore::new();
        let landed = GpuPass::WorldRaster.ordinal() + 1;
        for pass in GpuPass::ALL.into_iter().take(landed) {
            assert!(
                core.begin_pass(21, pass).is_some(),
                "begin {}",
                pass.label()
            );
            assert!(core.end_pass(21, pass).is_some(), "end {}", pass.label());
        }
        let plan = core.plan_resolve(21).expect("plan");
        // 16 labels × 2 timestamps + the frame-end timestamp fit with headroom.
        assert_eq!(plan.query_count, 33);
        assert!(plan.query_count <= TIMING_MAX_QUERIES_PER_SLOT);
        assert!(core.on_submitted(21, 5));
        let reaped = core.poll(5);
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].spans.len(), landed);
        let ticks: Vec<u64> = (0..plan.query_count as u64).map(|i| i * 100).collect();
        let (frame, anomalies) = summarize_reaped(&reaped[0], &ticks, 10_000_000);
        assert_eq!(anomalies, 0);
        assert_eq!(frame.passes.len(), landed);
        // Summary ordinals are ascending with world_raster last, its span is exactly the two
        // adjacent timestamps recorded by begin/end (10 us at 10 MHz / 100 ticks).
        let last = frame.passes.last().expect("world raster row");
        assert_eq!(last.0, GpuPass::WorldRaster.ordinal());
        assert!((last.1 - 10.0).abs() < 1.0e-9);
        let text = format_report(&TimingHeader::default(), &[frame]);
        let frame_line = text.lines().nth(1).expect("frame line");
        assert!(frame_line.contains(" rt_build_us="));
        assert!(frame_line.ends_with(" world_raster_us=10.000"));
    }

    #[test]
    fn every_label_twice_still_fits_the_slot_and_appended_labels_report_in_order() {
        let mut core = TimingRingCore::new();
        for _ in 0..2 {
            for pass in GpuPass::ALL {
                assert!(
                    core.begin_pass(22, pass).is_some(),
                    "begin {}",
                    pass.label()
                );
                assert!(core.end_pass(22, pass).is_some(), "end {}", pass.label());
            }
        }
        let plan = core.plan_resolve(22).expect("plan");
        // 23 labels × two spans × two timestamps + the frame-end timestamp: 93 <= 128.
        assert_eq!(plan.query_count, GPU_PASS_COUNT as u32 * 4 + 1);
        assert!(plan.query_count <= TIMING_MAX_QUERIES_PER_SLOT);
        assert!(core.on_submitted(22, 9));
        let reaped = core.poll(9);
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].spans.len(), GPU_PASS_COUNT * 2);
        // Every timestamp step is 100 ticks at 10 MHz = 10 us. Consecutive begin/end pairs make
        // each span exactly 10 us, and two spans per label sum to 20 us.
        let ticks: Vec<u64> = (0..plan.query_count as u64).map(|i| i * 100).collect();
        let (frame, anomalies) = summarize_reaped(&reaped[0], &ticks, 10_000_000);
        assert_eq!(anomalies, 0);
        assert_eq!(frame.passes.len(), GPU_PASS_COUNT);
        for (index, (ordinal, us)) in frame.passes.iter().enumerate() {
            assert_eq!(*ordinal, index);
            assert!(
                (*us - 20.0).abs() < 1.0e-9,
                "{} sum",
                GPU_PASS_LABELS[index]
            );
        }
        let text = format_report(&TimingHeader::default(), &[frame]);
        let frame_line = text.lines().nth(1).expect("frame line");
        assert!(frame_line.contains(" world_raster_us=20.000 world_sky_us=20.000"));
        assert!(frame_line.ends_with(" world_always_on_top_depth_us=20.000"));
        assert_eq!(frame_line.matches("_us=").count(), GPU_PASS_COUNT + 1);
    }
}
