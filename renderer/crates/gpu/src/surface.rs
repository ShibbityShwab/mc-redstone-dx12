//! HWND-bound flip-model surface: configure, acquire, present, resize and teardown (W2, S1/S4).
//!
//! The frozen oracle represents this state with sentinel integers on `Dx12Surface`
//! (`native/src/dx12_device.h:841-885`): `currentImageIndex = -1` means "nothing acquired",
//! `presentSurface` resets it, and `configureSurface` treats a non-negative index as "present it
//! before `ResizeBuffers`" (`dx12_surface.cpp:577-585, 1803-1807`). The porting manifest
//! (`PORTING-MANIFEST-core.md` §2) explicitly asks for a state machine instead:
//! `Idle | Acquired(idx) | Presented`. This module implements that plus the failure states the
//! oracle encoded as `suboptimal`/lost booleans.
//!
//! # Lifecycle
//!
//! ```text
//! Surface::create ──▶ Created
//!        configure ──▶ Resizing ──▶ Idle ──acquire──▶ Acquired(idx)
//!                                     ▲                   │
//!                                     │                present
//!                                     │                   ▼
//!                                     └─────────────── Presented
//!
//! any state ──(fatal resize / GetBuffer / present device loss)──▶ Lost
//! teardown   ──▶ Closed
//! ```
//!
//! `acquire` returns an [`Acquired`] handle that borrows the back-buffer resource; the borrow
//! ends before [`Surface::present`], which is exactly the frame boundary the oracle needed
//! `GetCurrentBackBufferIndex` to rotate across.
//!
//! # Per-buffer fences
//!
//! [`BufferFences`] is the typed form of the oracle's two parallel vectors:
//!
//! * `surfaceFences` — written by `submitCommandList` with the queue-fence value of the frame
//!   that last wrote this back buffer (`dx12_device.cpp:2813-2824`), waited in `acquireSurface`
//!   (`dx12_surface.cpp:924-944`);
//! * `surfacePresentFences` — display-controller completion, signalled by the async presenter
//!   after `Present` and awaited by `destroySurface` (`dx12_surface.cpp:1843-1862`).
//!
//! [`Surface::note_submitted`] is the W2 command handoff. [`Surface::present`] records a
//! surface present fence itself; [`Surface::note_presented`] exists for a W6 async presenter
//! that performs its own Present. Configure, teardown and `Drop` drain the queue and present
//! fences before releasing any back-buffer resource (validation ERROR 921 rule).
//!
//! # HDR/SDR
//!
//! The format is fixed at swapchain creation. `configure` re-runs the HDR decision (through the
//! 2 s cache in [`crate::swapchain`]) and a changed format forces a full swapchain recreate —
//! the restart requirement is `renderer/docs/SURFACE.md` §4.
//!
//! # No passes
//!
//! This layer deliberately creates no pipelines and records no commands. W3's `blit` /
//! `hud_composite` record into `acquired()` + `rtv_handle()`; W5's present hook runs between
//! `acquire` and `present`. The contracts are documented in `SURFACE.md` §6, not implemented
//! here.

#![allow(unsafe_code)] // D3D12/DXGI/Win32 calls; every block has a SAFETY comment.

use std::fmt;
use std::time::Duration;

use thiserror::Error;

use redstone_diag::{Level, diag, evidence};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_DESCRIPTOR_HANDLE, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, IDXGIFactory4, IDXGISwapChain3,
};
use windows::core::Interface;

use crate::device::{Device, Queue};
use crate::error::{GpuError, Hr};
use crate::fence::{DEFAULT_WAIT_TIMEOUT, Fence};
use crate::heap::{
    DescriptorHeap, DescriptorHeapType, HeapError, HeapSlot, PERSISTENT_RTV_HEAP_SLOTS,
};
use crate::swapchain::{
    HdrClock, HdrConfig, HdrDecision, HdrFormatCache, MAX_FLIP_BUFFER_COUNT, MIN_FLIP_BUFFER_COUNT,
    PresentHr, PresentMode, PresentParams, SURFACE_BUFFER_COUNT, SwapChain, SwapChainConfig,
    SwapChainError, SwapChainFormat, choose_format, classify_present, detect_output, hr_text,
    resize_should_retry,
};

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A surface operation failure.
#[derive(Debug, Error)]
pub enum SurfaceError {
    /// A swapchain-creation/resize failure.
    #[error(transparent)]
    SwapChain(#[from] SwapChainError),

    /// A device-queue/fence failure.
    #[error(transparent)]
    Gpu(#[from] GpuError),

    /// A descriptor-heap failure (the persistent back-buffer RTV heap).
    #[error(transparent)]
    Heap(#[from] HeapError),

    /// `dx12CreateSurface` must receive the game window; composition still needs an HWND.
    #[error("surface creation requires a valid HWND: {reason}")]
    NoWindow {
        /// Why the handle was rejected.
        reason: &'static str,
    },

    /// The swapchain exists but `configure` has not fetched the back buffers yet.
    #[error("surface is not configured; call configure(width, height, present_mode) first")]
    NotConfigured,

    /// The swapchain has been released (teardown or a failed recreate).
    #[error("surface has no swapchain")]
    NotCreated,

    /// The state machine rejected the call.
    #[error("surface state {state} does not allow {operation}")]
    WrongState {
        /// Static operation label.
        operation: &'static str,
        /// State observed when the call was rejected.
        state: SurfaceState,
    },

    /// `GetCurrentBackBufferIndex` returned an index the surface does not own.
    #[error("back buffer {index} is out of range for {count} buffer(s)")]
    BackBufferIndex {
        /// Reported index.
        index: u32,
        /// Configured back-buffer count.
        count: u32,
    },

    /// A back buffer is still referenced by the GPU and its fence did not complete.
    #[error("back buffer {index} fence wait (value {needed}) failed: {source}")]
    BackBufferFence {
        /// Back-buffer index.
        index: u32,
        /// Queue-fence value the acquire had to wait for.
        needed: u64,
        /// The underlying fence failure (timeout or device-lost HRESULT).
        #[source]
        source: GpuError,
    },

    /// A resize request the oracle rejects without touching the swapchain.
    #[error("surface resize rejected: {reason}")]
    InvalidResize {
        /// Why the request was rejected.
        reason: String,
    },

    /// A device-removal HRESULT, with the DRED report appended.
    #[error("device lost at {site}: {report}")]
    DeviceLost {
        /// Static call site.
        site: &'static str,
        /// Failing HRESULT.
        hr: Hr,
        /// The line written through `redstone_diag::dred`.
        report: String,
    },

    /// The surface cannot be used again (failed recreate/refresh).
    #[error("surface is lost: {reason}")]
    Lost {
        /// What made the surface unusable.
        reason: String,
    },

    /// The swapchain is owned by AMD Frame Generation and this operation would resize/recreate it.
    ///
    /// The surface must be restored to its own swapchain first
    /// ([`Surface::restore_created_swapchain`]) — the FI swapchain's lifetime belongs to the FFX
    /// context and it must be destroyed under device idle.
    #[error(
        "surface swapchain is owned by AMD Frame Generation; {operation} must go through the FG \
         runtime"
    )]
    ExternalSwapChain {
        /// The rejected operation.
        operation: &'static str,
    },
}

impl SurfaceError {
    /// Whether this error represents a removed/hung/reset device.
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::DeviceLost { .. } => true,
            Self::Gpu(error) => error.is_device_lost(),
            Self::SwapChain(error) => error.is_device_lost(),
            Self::Heap(error) => error.is_device_lost(),
            Self::BackBufferFence { source, .. } => source.is_device_lost(),
            Self::NoWindow { .. }
            | Self::NotConfigured
            | Self::NotCreated
            | Self::WrongState { .. }
            | Self::BackBufferIndex { .. }
            | Self::InvalidResize { .. }
            | Self::ExternalSwapChain { .. }
            | Self::Lost { .. } => false,
        }
    }

    /// The raw HRESULT carried by this error, when it has one.
    pub fn hr(&self) -> Option<Hr> {
        match self {
            Self::DeviceLost { hr, .. } => Some(*hr),
            Self::Gpu(error) => error.hr(),
            Self::SwapChain(error) => error.hr(),
            Self::Heap(error) => error.hr(),
            Self::BackBufferFence { source, .. } => source.hr(),
            _ => None,
        }
    }
}

/// Map a swapchain failure, adding the DRED report when the HRESULT is device loss.
fn map_swap_chain_error(
    device: &Device,
    site: &'static str,
    error: SwapChainError,
) -> SurfaceError {
    if let Some(hr) = error.hr() {
        if redstone_diag::dred::is_device_lost_hr(hr) {
            return SurfaceError::DeviceLost {
                site,
                hr,
                report: device.report_device_lost(site, hr),
            };
        }
    }
    SurfaceError::SwapChain(error)
}

/// Map a device-foundation failure, adding the DRED report when it is device loss.
fn surface_gpu_error(device: &Device, site: &'static str, error: GpuError) -> SurfaceError {
    if let GpuError::DeviceLost { hr, report, .. } = &error {
        return SurfaceError::DeviceLost {
            site,
            hr: *hr,
            report: report.clone(),
        };
    }
    if error.is_device_lost() {
        if let Some(hr) = error.hr() {
            return SurfaceError::DeviceLost {
                site,
                hr,
                report: device.report_device_lost(site, hr),
            };
        }
    }
    SurfaceError::Gpu(error)
}

fn map_fence_error(device: &Device, index: u32, needed: u64, error: GpuError) -> SurfaceError {
    match surface_gpu_error(device, "acquireSurface", error) {
        SurfaceError::DeviceLost { site, hr, report } => {
            SurfaceError::DeviceLost { site, hr, report }
        }
        SurfaceError::Gpu(source) => SurfaceError::BackBufferFence {
            index,
            needed,
            source,
        },
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Resize policy
// ---------------------------------------------------------------------------

/// The oracle's pre-ResizeBuffers guards (`configureSurface` `:523-540`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeDecision {
    /// The request is usable (it may still be a no-op if the size is unchanged).
    Proceed,
    /// `WM_SIZE` carried 0 in a dimension (minimise/border drag); keep the old size.
    ZeroSize,
    /// A width-unchanged height jump of more than 2x, which the oracle treats as a bad
    /// `glfwGetFramebufferSize` sample (for example `854x1048` instead of `854x480`).
    InvalidHeight,
}

/// Reproduce the oracle's zero-size and implausible-height guards.
pub fn resize_decision(
    width: u32,
    height: u32,
    current_width: u32,
    current_height: u32,
) -> ResizeDecision {
    if width == 0 || height == 0 {
        return ResizeDecision::ZeroSize;
    }
    if current_width > 0
        && current_height > 0
        && width == current_width
        && u64::from(height) > u64::from(current_height) * 2
    {
        return ResizeDecision::InvalidHeight;
    }
    ResizeDecision::Proceed
}

// ---------------------------------------------------------------------------
// State machine
// ---------------------------------------------------------------------------

/// The surface lifecycle. The acquire/present subset is the manifest's
/// `Idle | Acquired(idx) | Presented`; the rest are the failure/teardown states the oracle
/// represented with booleans and null handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurfaceState {
    /// `create` succeeded, `configure` has not fetched back buffers yet.
    Created,
    /// Configured and ready to acquire.
    Idle,
    /// `acquire` returned this back buffer; `present` has not run.
    Acquired {
        /// Acquired back-buffer index.
        index: u32,
    },
    /// `present` ran; ownership of the back buffer returned to DXGI.
    Presented,
    /// `configure` is rebuilding back buffers; acquire/present are illegal.
    Resizing,
    /// `teardown` ran; only drop is legal.
    Closed,
    /// A fatal device-lost/failed-recreate state.
    Lost,
}

impl SurfaceState {
    /// The acquired back-buffer index, when in [`SurfaceState::Acquired`].
    pub const fn acquired_index(self) -> Option<u32> {
        match self {
            Self::Acquired { index } => Some(index),
            _ => None,
        }
    }

    /// Whether `acquire` is legal in this state.
    pub const fn can_acquire(self) -> bool {
        matches!(self, Self::Idle | Self::Presented)
    }

    /// The typed rejection for this state.
    fn wrong_state(self, operation: &'static str) -> SurfaceError {
        SurfaceError::WrongState {
            operation,
            state: self,
        }
    }

    /// `Idle`/`Presented` -> `Acquired(index)`.
    pub fn try_acquire(&mut self, index: u32) -> Result<(), SurfaceError> {
        if !self.can_acquire() {
            return Err(self.wrong_state("acquire"));
        }
        *self = Self::Acquired { index };
        Ok(())
    }

    /// `Acquired(index)`/`Idle`/`Presented` -> `Presented`.
    ///
    /// Returns the released index for the normal path, or `None` for the oracle's legal
    /// "present without acquire" empty flip (Java presents even after a failed deferred acquire).
    pub fn begin_present(&mut self) -> Result<Option<u32>, SurfaceError> {
        match *self {
            Self::Acquired { index } => {
                *self = Self::Presented;
                Ok(Some(index))
            }
            Self::Idle | Self::Presented => {
                *self = Self::Presented;
                Ok(None)
            }
            Self::Created => Err(SurfaceError::NotConfigured),
            _ => Err(self.wrong_state("present")),
        }
    }

    /// Any live state -> `Resizing`, returning the acquired index that must be presented to
    /// release it before `ResizeBuffers` (`configureSurface` `:577-585`).
    pub fn begin_resize(&mut self) -> Result<Option<u32>, SurfaceError> {
        match *self {
            Self::Acquired { index } => {
                *self = Self::Resizing;
                Ok(Some(index))
            }
            Self::Created | Self::Idle | Self::Presented | Self::Resizing => {
                *self = Self::Resizing;
                Ok(None)
            }
            _ => Err(self.wrong_state("configure")),
        }
    }

    /// `Resizing` -> `Idle`.
    pub fn finish_resize(&mut self) -> Result<(), SurfaceError> {
        if *self != Self::Resizing {
            return Err(self.wrong_state("finish_resize"));
        }
        *self = Self::Idle;
        Ok(())
    }

    /// Mark the surface unusable.
    pub fn mark_lost(&mut self) {
        *self = Self::Lost;
    }

    /// Any state except `Closed` -> `Closed`.
    pub fn begin_teardown(&mut self) -> Result<(), SurfaceError> {
        if *self == Self::Closed {
            return Err(self.wrong_state("teardown"));
        }
        *self = Self::Closed;
        Ok(())
    }
}

impl fmt::Display for SurfaceState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Created => formatter.write_str("created"),
            Self::Idle => formatter.write_str("idle"),
            Self::Acquired { index } => write!(formatter, "acquired({index})"),
            Self::Presented => formatter.write_str("presented"),
            Self::Resizing => formatter.write_str("resizing"),
            Self::Closed => formatter.write_str("closed"),
            Self::Lost => formatter.write_str("lost"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-buffer fences
// ---------------------------------------------------------------------------

/// Per-back-buffer submit and present fence values (the oracle's two `Vec<UINT64>`s).
///
/// A value of 0 means "no submission/present recorded for this buffer yet" — fence values
/// start at 0 and are never assigned by [`crate::fence::Fence`] as a *completed* signal before
/// the first submit, so 0 is the natural empty value and keeps `wait` cheap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferFences {
    submit: Vec<u64>,
    present: Vec<u64>,
}

impl BufferFences {
    /// Empty fence tables for `count` back buffers.
    pub fn new(count: u32) -> Self {
        Self {
            submit: vec![0; count as usize],
            present: vec![0; count as usize],
        }
    }

    /// Number of tracked buffers.
    pub fn count(&self) -> u32 {
        self.submit.len() as u32
    }

    /// The queue-fence value recorded by the last submit that wrote `index` (0 = none).
    pub fn submit_value(&self, index: u32) -> u64 {
        self.submit.get(index as usize).copied().unwrap_or(0)
    }

    /// The display-controller fence recorded after the last present of `index` (0 = none).
    pub fn present_value(&self, index: u32) -> u64 {
        self.present.get(index as usize).copied().unwrap_or(0)
    }

    /// The largest present fence recorded for any buffer (`destroySurface` waits this).
    pub fn max_present(&self) -> u64 {
        self.present.iter().copied().max().unwrap_or(0)
    }

    /// Record the queue-fence value of the frame that wrote `index`.
    pub fn record_submit(&mut self, index: u32, value: u64) -> Result<(), SurfaceError> {
        let count = self.count();
        let slot = self
            .submit
            .get_mut(index as usize)
            .ok_or(SurfaceError::BackBufferIndex { index, count })?;
        *slot = value;
        Ok(())
    }

    /// Record the display-controller fence after presenting `index`.
    pub fn record_present(&mut self, index: u32, value: u64) -> Result<(), SurfaceError> {
        let count = self.count();
        let slot = self
            .present
            .get_mut(index as usize)
            .ok_or(SurfaceError::BackBufferIndex { index, count })?;
        *slot = value;
        Ok(())
    }

    /// Rebuild the tables for a new back-buffer count (resize/recreate).
    pub fn reset(&mut self, count: u32) {
        self.submit = vec![0; count as usize];
        self.present = vec![0; count as usize];
    }

    /// Clear every recorded value without changing the count.
    pub fn clear(&mut self) {
        self.submit.fill(0);
        self.present.fill(0);
    }
}

/// Proof that the surface fence was signalled on the render queue and waited after the last
/// Present. Only [`Surface::drain_gpu`]/[`Surface::drain_gpu_raw`] produce it, so
/// [`release_back_buffers`] cannot be reached without a completed queue drain (the validation
/// layer's ERROR 921 is a final-release of a back buffer while GPU work is in flight).
#[derive(Debug, Clone, Copy)]
struct DrainedQueue;

/// Release every reference to the old back buffers before a swapchain resize/recreate.
///
/// D3D12's flip model requires this: `ResizeBuffers` returns `DXGI_ERROR_INVALID_CALL`
/// (`0x887A0001`) on every attempt while any reference to an old back buffer is alive. The
/// oracle does `s->backBuffers.clear(); s->rtvHandles.clear();` immediately before the call
/// (`dx12_surface.cpp:599-606`). The per-buffer fence tables are reset because the old indices
/// no longer exist; the RTV descriptors are overwritten when the new buffers are fetched.
///
/// Returns the number of resources dropped so a diagnostic caller can log it.
fn release_back_buffers<T>(
    _drained: &DrainedQueue,
    back_buffers: &mut Vec<T>,
    fences: &mut BufferFences,
) -> usize {
    let released = back_buffers.len();
    back_buffers.clear();
    fences.reset(0);
    released
}

// ---------------------------------------------------------------------------
// Public results
// ---------------------------------------------------------------------------

/// What `configure` did. `Unchanged`/`Skipped*` mirror the oracle's early `return true`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigureOutcome {
    /// Back buffers were (re)created.
    Configured {
        /// Window width the surface now uses.
        width: u32,
        /// Window height the surface now uses.
        height: u32,
        /// Back buffers fetched (`GetBuffer` count).
        buffer_count: u32,
        /// `ResizeBuffers` succeeded.
        resized: bool,
        /// The swapchain was recreated (format change or ResizeBuffers failure).
        recreated: bool,
        /// The HDR decision changed since the last configure.
        format_changed: bool,
    },
    /// The size and format were already current; nothing was touched.
    Unchanged,
    /// `WM_SIZE` carried zero; the old size was kept.
    SkippedZeroSize,
    /// The height jump failed the oracle's 2x guard; the old size was kept.
    SkippedInvalidHeight,
}

/// The swapchain work `configure` must do for a given request.
///
/// The decision is pure so the "normal resize uses `ResizeBuffers`, not the recreate
/// fallback" contract has a CPU test; the GPU probe asserts the same flag combination on real
/// hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigureAction {
    /// Same size and format: nothing to do.
    Unchanged,
    /// First configure at the creation size: fetch the back buffers without resizing.
    RefreshOnly,
    /// `ResizeBuffers` (the normal `WM_SIZE` path).
    ResizeBuffers,
    /// Recreate the swapchain because the HDR format changed.
    Recreate,
}

/// Decide what `configure` does. Format changes win over every size rule.
pub fn configure_action(
    format_changed: bool,
    first_configure: bool,
    size_matches: bool,
) -> ConfigureAction {
    if format_changed {
        ConfigureAction::Recreate
    } else if size_matches && first_configure {
        ConfigureAction::RefreshOnly
    } else if size_matches {
        ConfigureAction::Unchanged
    } else {
        ConfigureAction::ResizeBuffers
    }
}

/// What a `Present` call meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentStatus {
    /// `S_OK` (or another benign success code).
    Presented,
    /// `DXGI_ERROR_WAS_STILL_DRAWING` from a mailbox (`DO_NOT_WAIT`) present: the previous
    /// frame still owns the flip queue, so this frame was dropped. Not a surface failure.
    Skipped,
    /// `DXGI_STATUS_OCCLUDED`; the surface is suboptimal.
    Occluded,
    /// `DXGI_STATUS_MODE_CHANGED`; the surface is suboptimal.
    ModeChanged,
    /// A non-device-lost failure HRESULT (reported, not fatal, like the oracle).
    Failed(Hr),
}

/// The outcome of [`Surface::present`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentOutcome {
    /// Back buffer released by this present (`None` for the legal empty flip).
    pub released_index: Option<u32>,
    /// Classified `Present` HRESULT.
    pub status: PresentStatus,
    /// Whether the surface is currently suboptimal.
    pub suboptimal: bool,
    /// `Present` sync interval used.
    pub sync_interval: u32,
    /// Raw `DXGI_PRESENT_*` flags used.
    pub flags: u32,
}

/// The acquired back buffer. The borrow ends before [`Surface::present`] is callable.
pub struct Acquired<'a> {
    index: u32,
    resource: &'a ID3D12Resource,
}

impl Acquired<'_> {
    /// Back-buffer index (`GetCurrentBackBufferIndex`).
    pub const fn index(&self) -> u32 {
        self.index
    }

    /// The back-buffer resource; W3 records the blit/HUD into an RTV of this resource.
    pub fn resource(&self) -> &ID3D12Resource {
        self.resource
    }

    /// The raw COM pointer for JNI (`dx12GetBackBufferHandle` returns a `uintptr_t`).
    pub fn raw_handle(&self) -> usize {
        self.resource.as_raw() as usize
    }
}

// ---------------------------------------------------------------------------
// Surface configuration
// ---------------------------------------------------------------------------

/// Everything needed to create a surface.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceConfig {
    /// The game window (Java passes `GLFW`'s `HWND`).
    pub hwnd: HWND,
    /// Initial width; `configure` may resize immediately.
    pub width: u32,
    /// Initial height.
    pub height: u32,
    /// Java `GpuSurface.PresentMode`.
    pub present_mode: PresentMode,
    /// Resolved HDR configuration (`dx12SetHdrConfig`).
    pub hdr: HdrConfig,
    /// Back-buffer count; defaults to [`SURFACE_BUFFER_COUNT`] (4).
    pub buffer_count: u32,
}

impl SurfaceConfig {
    /// A config with the shipped defaults (`hdr=0`, FIFO, 4 buffers).
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Self {
        Self {
            hwnd,
            width,
            height,
            present_mode: PresentMode::DEFAULT,
            hdr: HdrConfig::OFF,
            buffer_count: SURFACE_BUFFER_COUNT,
        }
    }
}

/// The persistent back-buffer view: resource + its RTV in the surface-owned heap.
struct BackBuffer {
    resource: ID3D12Resource,
    rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
}

/// An HWND-bound DXGI flip-model surface.
pub struct Surface {
    hwnd: HWND,
    swap_chain: Option<SwapChain>,
    back_buffers: Vec<BackBuffer>,
    rtv_heap: Option<DescriptorHeap>,
    /// A second COM reference to the device's direct queue. `Drop` cannot borrow `Device`, but
    /// it must still be able to signal a queue fence before releasing back buffers.
    queue: Queue,
    /// Surface-owned fence for present/drain ordering. It is independent of the command
    /// layer's device fence, so signalling it here cannot perturb submit/fence values.
    gpu_fence: Fence,
    format: SwapChainFormat,
    hdr: HdrConfig,
    hdr_cache: HdrFormatCache,
    hdr_clock: HdrClock,
    present_mode: PresentMode,
    width: u32,
    height: u32,
    buffer_count: u32,
    state: SurfaceState,
    last_blit_index: Option<u32>,
    last_presented_index: Option<u32>,
    suboptimal: bool,
    fences: BufferFences,
    generation: u32,
    present_count: u64,
}

impl Surface {
    /// Create the swapchain for `config.hwnd` and choose the initial HDR/SDR format.
    ///
    /// The oracle deliberately does **not** make the surface active/fetch back buffers here
    /// (`dx12_surface.cpp:506-508`); [`Self::configure`] does that, so a render thread cannot
    /// acquire before the back buffers exist.
    pub fn create(device: &Device, config: SurfaceConfig) -> Result<Self, SurfaceError> {
        if config.hwnd.is_invalid() {
            return Err(SurfaceError::NoWindow {
                reason: "dx12CreateSurface received hwnd=0",
            });
        }
        config.hdr.log();

        // The adapter that created the device owns the factory; do not open a second factory.
        // SAFETY: the adapter is live and GetParent returns an owned IDXGIFactory4.
        let factory: IDXGIFactory4 =
            unsafe { device.raw_adapter().GetParent() }.map_err(|error| {
                SurfaceError::SwapChain(SwapChainError::from_windows(
                    "IDXGIAdapter1::GetParent::<IDXGIFactory4>",
                    &error,
                ))
            })?;

        let clock = HdrClock::new();
        let mut hdr_cache = HdrFormatCache::new();
        let decision = choose_and_log(&config.hdr, config.hwnd, &mut hdr_cache, clock.now_ms());
        let width = config.width.max(1);
        let height = config.height.max(1);
        let swap_chain_config = SwapChainConfig {
            hwnd: config.hwnd,
            width,
            height,
            format: decision.format,
            buffer_count: config.buffer_count,
        };
        let swap_chain = SwapChain::create(device.queue().raw(), &factory, &swap_chain_config)
            .map_err(|error| map_swap_chain_error(device, "createSurface", error))?;
        // A surface-owned queue reference + fence: `present` signals it after each Present and
        // `drain`/`Drop` wait it before any back-buffer release. The device's own fence cannot
        // be used safely from `Drop` (no Device reference) and `Device::wait_idle` only waits
        // values already handed out by the command layer (none, before the first submit).
        let queue = Queue::from_raw(
            device.queue().raw().clone(),
            device.queue().timestamp_frequency(),
        );
        let gpu_fence = device
            .create_fence(0)
            .map_err(|error| surface_gpu_error(device, "createSurface: surface fence", error))?;
        let format = swap_chain.format();
        let buffer_count = swap_chain.buffer_count();
        if format.is_hdr() {
            evidence(format!(
                "[dx12-hdr] surface created: fmt={} hdr=1 (R10G10B10A2 PQ/P2020) bbCount={}",
                format.dxgi().0,
                buffer_count
            ));
        } else {
            evidence(format!(
                "[dx12-hdr] surface created: fmt={} hdr=0 (SDR R8G8B8A8); {}",
                format.dxgi().0,
                decision.note
            ));
        }

        Ok(Self {
            hwnd: config.hwnd,
            swap_chain: Some(swap_chain),
            back_buffers: Vec::new(),
            rtv_heap: None,
            queue,
            gpu_fence,
            format,
            hdr: config.hdr,
            hdr_cache,
            hdr_clock: clock,
            present_mode: config.present_mode,
            width,
            height,
            buffer_count,
            state: SurfaceState::Created,
            last_blit_index: None,
            last_presented_index: None,
            suboptimal: false,
            fences: BufferFences::new(0),
            generation: 0,
            present_count: 0,
        })
    }

    // -- configure ---------------------------------------------------------

    /// Apply a `WM_SIZE`/initial configuration: resize or recreate the swapchain and refresh
    /// the back buffers/RTVs.
    ///
    /// Mirrors `configureSurface` (`dx12_surface.cpp:516-885`): zero-size and implausible-height
    /// samples are skipped; the size is updated only on success; `ResizeBuffers` is retried with
    /// the oracle's 2/4/…/512 ms schedule; a format change or exhausted retries recreate the
    /// swapchain.
    pub fn configure(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
        present_mode: PresentMode,
    ) -> Result<ConfigureOutcome, SurfaceError> {
        match resize_decision(width, height, self.width, self.height) {
            ResizeDecision::ZeroSize => {
                self.present_mode = present_mode;
                return Ok(ConfigureOutcome::SkippedZeroSize);
            }
            ResizeDecision::InvalidHeight => {
                self.present_mode = present_mode;
                evidence(format!(
                    "configureSurface: rejecting invalid height {} (current {}), keeping old",
                    height, self.height
                ));
                return Ok(ConfigureOutcome::SkippedInvalidHeight);
            }
            ResizeDecision::Proceed => {}
        }
        self.present_mode = present_mode;

        // HDR10: format/colour space are fixed at creation, so a decision change forces a
        // recreate. The decision is re-probed through the 2 s cache on every configure.
        let now_ms = self.hdr_clock.now_ms();
        let decision = choose_and_log(&self.hdr, self.hwnd, &mut self.hdr_cache, now_ms);
        let want_format = decision.format;
        let format_changed = want_format != self.format;
        if format_changed {
            evidence(format!(
                "[dx12-hdr] surface format change {} -> {} (hdr={}): recreating swapchain",
                self.format.dxgi().0,
                want_format.dxgi().0,
                u8::from(want_format.is_hdr())
            ));
        }

        let first_configure = self.state == SurfaceState::Created;
        let action = configure_action(
            format_changed,
            first_configure,
            width == self.width && height == self.height,
        );

        if action == ConfigureAction::Unchanged {
            evidence(format!(
                "configureSurface: size unchanged {}x{}, skip ResizeBuffers",
                width, height
            ));
            return Ok(ConfigureOutcome::Unchanged);
        }

        // An FFX-created FrameInterpolation swapchain has no resize contract: its lifetime belongs
        // to the FG context, so a size/format change must destroy and recreate it through the FG
        // runtime. Refuse instead of issuing a ResizeBuffers that cannot succeed.
        if self.is_external_swapchain() {
            return Err(SurfaceError::ExternalSwapChain {
                operation: "configure a different size/format",
            });
        }

        let released = self.state.begin_resize()?;
        if let Some(index) = released {
            evidence(format!(
                "configureSurface: releasing acquired backbuffer idx={} before ResizeBuffers",
                index
            ));
            // Oracle `Present(0, 0)`: release ownership without caring about the result.
            let hr = self.swap_chain_ref()?.present(PresentParams {
                sync_interval: 0,
                flags: 0,
            });
            if hr != 0 {
                diag!(
                    Level::Debug,
                    "configureSurface: release present returned {}",
                    hr_text(hr)
                );
            }
        }

        if let Some(swap_chain) = &self.swap_chain {
            swap_chain.unbind_composition();
        }
        // `Device::wait_idle` only waits fence values the command layer already handed out;
        // before the first submit it is a no-op and does not drain a Present. Signal a fresh
        // value on the surface fence and wait it, then wait the recorded present fences, before
        // any back buffer can be released (`configureSurface`'s oracle deviceWaitIdle order).
        let drained = match self.drain_gpu(device, Some(DEFAULT_WAIT_TIMEOUT)) {
            Ok(drained) => drained,
            Err(error) => {
                self.state.mark_lost();
                return Err(error);
            }
        };
        if let Err(error) = self.wait_present_fences(device, Some(DEFAULT_WAIT_TIMEOUT)) {
            self.state.mark_lost();
            return Err(error);
        }
        evidence(format!(
            "configureSurface: idle ok, ResizeBuffers {}x{} mode={}",
            width,
            height,
            present_mode.ordinal()
        ));

        // D3D12 flip-model hard requirement: `ResizeBuffers` returns
        // DXGI_ERROR_INVALID_CALL (0x887A0001) on every attempt while any reference to an old
        // back buffer is alive. The oracle clears `backBuffers`/`rtvHandles` immediately before
        // the call (dx12_surface.cpp:599-606); this layer must drop the `ID3D12Resource`
        // references in `BackBuffer` the same way, or a fresh resize never succeeds and the
        // probe only passes through the recreate fallback.
        release_back_buffers(&drained, &mut self.back_buffers, &mut self.fences);

        let mut resized = false;
        let mut recreated = false;
        match action {
            ConfigureAction::Recreate => {
                evidence("configureSurface: skipping ResizeBuffers (format change)");
                evidence("configureSurface: swapchain format changed, falling back to recreate");
                if let Err(error) = self.recreate(device, width, height, want_format, &drained) {
                    self.state.mark_lost();
                    return Err(error);
                }
                recreated = true;
            }
            ConfigureAction::RefreshOnly => {
                // Creation used this exact size; the swapchain is already the target size and
                // the back-buffer references were just cleared, so the refresh re-fetches them.
            }
            ConfigureAction::ResizeBuffers => {
                match self.resize_buffers_with_retry(device, width, height) {
                    Ok(()) => resized = true,
                    Err(error) if error.is_device_lost() => {
                        self.state.mark_lost();
                        return Err(error);
                    }
                    Err(_error) => {
                        evidence(
                            "configureSurface: ResizeBuffers FAILED after 10 retries, falling back to recreate",
                        );
                        if let Err(recreate_error) =
                            self.recreate(device, width, height, want_format, &drained)
                        {
                            self.state.mark_lost();
                            return Err(recreate_error);
                        }
                        recreated = true;
                    }
                }
            }
            ConfigureAction::Unchanged => return Ok(ConfigureOutcome::Unchanged),
        }

        let rebind = match &self.swap_chain {
            Some(swap_chain) => swap_chain
                .rebind_composition()
                .map_err(SurfaceError::SwapChain),
            None => Err(SurfaceError::NotCreated),
        };
        if let Err(error) = rebind {
            self.state.mark_lost();
            return Err(error);
        }

        // Only the successful path updates the stored size (oracle `:837-840`).
        self.width = width;
        self.height = height;
        let buffer_count = match self.refresh_back_buffers(device) {
            Ok(count) => count,
            Err(error) => {
                self.state.mark_lost();
                return Err(error);
            }
        };
        self.state.finish_resize()?;
        self.generation = self.generation.wrapping_add(1);
        evidence(format!(
            "configureSurface: registered active surface={:p} bbCount={}",
            self as *const Self, buffer_count
        ));
        Ok(ConfigureOutcome::Configured {
            width,
            height,
            buffer_count,
            resized,
            recreated,
            format_changed,
        })
    }

    /// The oracle's retry loop (`:743-759`): 10 attempts, waits of 2/4/…/512 ms between them.
    fn resize_buffers_with_retry(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
    ) -> Result<(), SurfaceError> {
        const ATTEMPTS: u32 = 10;
        for retry in 0..ATTEMPTS {
            if retry > 0 {
                let wait_ms = 1u32 << retry;
                evidence(format!(
                    "configureSurface: retry {} after {}ms",
                    retry, wait_ms
                ));
                std::thread::sleep(Duration::from_millis(u64::from(wait_ms)));
            }
            let result = self.swap_chain_ref()?.resize_buffers(width, height);
            match result {
                Ok(()) => {
                    evidence(format!(
                        "configureSurface: ResizeBuffers ok (retry={})",
                        retry
                    ));
                    return Ok(());
                }
                Err(error) => {
                    let hr = error.hr().unwrap_or(0);
                    evidence(format!(
                        "configureSurface: ResizeBuffers failed {} (retry={})",
                        hr_text(hr),
                        retry
                    ));
                    if !resize_should_retry(hr) || retry + 1 == ATTEMPTS {
                        return Err(map_swap_chain_error(
                            device,
                            "configureSurface: ResizeBuffers",
                            error,
                        ));
                    }
                }
            }
        }
        Err(SurfaceError::Lost {
            reason: "ResizeBuffers retry loop did not return".to_owned(),
        })
    }

    /// Release the old swapchain and create a new one (size/format change).
    fn recreate(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
        format: SwapChainFormat,
        drained: &DrainedQueue,
    ) -> Result<(), SurfaceError> {
        let reuse = self
            .swap_chain
            .as_ref()
            .and_then(SwapChain::composition_refs);
        if let Some(swap_chain) = &self.swap_chain {
            swap_chain.unbind_composition();
        }
        // Release the old flip-model swapchain before creating the new one on the same HWND;
        // otherwise CreateSwapChainForHwnd returns E_ACCESSDENIED (oracle `:761-803`).
        self.swap_chain = None;
        release_back_buffers(drained, &mut self.back_buffers, &mut self.fences);

        let buffer_count = self.buffer_count;
        // SAFETY: the adapter is live; GetParent returns an owned IDXGIFactory4.
        let factory: IDXGIFactory4 =
            unsafe { device.raw_adapter().GetParent() }.map_err(|error| {
                SurfaceError::SwapChain(SwapChainError::from_windows(
                    "IDXGIAdapter1::GetParent::<IDXGIFactory4>",
                    &error,
                ))
            })?;
        let config = SwapChainConfig {
            hwnd: self.hwnd,
            width,
            height,
            format,
            buffer_count,
        };
        let swap_chain =
            SwapChain::create_with_reuse(device.queue().raw(), &factory, &config, reuse).map_err(
                |error| map_swap_chain_error(device, "configureSurface:recreate", error),
            )?;
        self.format = swap_chain.format();
        self.buffer_count = swap_chain.buffer_count();
        let composition = swap_chain.is_composition();
        self.swap_chain = Some(swap_chain);
        evidence(format!(
            "configureSurface: recreated swapchain {}x{} (composition={} fmt={} hdr={})",
            width,
            height,
            u8::from(composition),
            self.format.dxgi().0,
            u8::from(self.format.is_hdr())
        ));
        Ok(())
    }

    /// Adopt a swapchain created outside this layer: AMD Frame Generation's ForHwnd FI swapchain.
    ///
    /// The FI swapchain replaces the surface-created one. FFX handed the caller one owned
    /// `IDXGISwapChain4` reference; the caller passes a `IDXGISwapChain3` cast of that same object
    /// and keeps the FG runtime's own reference alive. This method:
    ///
    /// * validates the real desc (flip model, 2..=16 buffers, a format this surface can present);
    /// * drains the queue/present fences, releases the surface-created swapchain and its back
    ///   buffers, and adopts the FI swapchain with `allow_tearing = false`;
    /// * rebuilds the back-buffer/RTV/fence tables from the FI swapchain's real buffer count.
    ///
    /// The surface then acquires/presents through the FI swapchain, and `configure` refuses a
    /// size/format change until [`Self::restore_created_swapchain`] runs. The caller must be at a
    /// GPU-idle point and no back buffer may be acquired.
    pub fn adopt_external_swapchain(
        &mut self,
        device: &Device,
        swapchain: IDXGISwapChain3,
    ) -> Result<(), SurfaceError> {
        if matches!(self.state, SurfaceState::Closed | SurfaceState::Lost) {
            return Err(self.state.wrong_state("adopt_external_swapchain"));
        }
        if self.state.acquired_index().is_some() {
            return Err(self.state.wrong_state("adopt_external_swapchain"));
        }
        if self.is_external_swapchain() {
            return Err(SurfaceError::ExternalSwapChain {
                operation: "adopt a second external swapchain",
            });
        }
        // SAFETY: the caller guarantees a live FI swapchain; GetDesc1 returns a POD descriptor.
        let desc = unsafe { swapchain.GetDesc1() }.map_err(|error| {
            SurfaceError::SwapChain(SwapChainError::from_windows(
                "IDXGISwapChain3::GetDesc1",
                &error,
            ))
        })?;
        let format =
            SwapChainFormat::from_dxgi(desc.Format).ok_or(SurfaceError::ExternalSwapChain {
                operation: "unsupported external swapchain format",
            })?;
        if format != self.format {
            return Err(SurfaceError::ExternalSwapChain {
                operation: "external swapchain format differs from the surface",
            });
        }
        if !(MIN_FLIP_BUFFER_COUNT..=MAX_FLIP_BUFFER_COUNT).contains(&desc.BufferCount) {
            return Err(SurfaceError::SwapChain(SwapChainError::BufferCount {
                count: desc.BufferCount,
                min: MIN_FLIP_BUFFER_COUNT,
                max: MAX_FLIP_BUFFER_COUNT,
            }));
        }
        if desc.SwapEffect != DXGI_SWAP_EFFECT_FLIP_DISCARD
            && desc.SwapEffect != DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL
        {
            return Err(SurfaceError::ExternalSwapChain {
                operation: "external swapchain is not flip model",
            });
        }

        let released = self.state.begin_resize()?;
        debug_assert!(
            released.is_none(),
            "an acquired back buffer is rejected above"
        );
        let drained = match self.drain_gpu(device, Some(DEFAULT_WAIT_TIMEOUT)) {
            Ok(drained) => drained,
            Err(error) => {
                self.state.mark_lost();
                return Err(error);
            }
        };
        if let Err(error) = self.wait_present_fences(device, Some(DEFAULT_WAIT_TIMEOUT)) {
            self.state.mark_lost();
            return Err(error);
        }
        if let Some(old) = &self.swap_chain {
            old.unbind_composition();
        }
        self.swap_chain = None;
        release_back_buffers(&drained, &mut self.back_buffers, &mut self.fences);
        let tier = crate::swapchain::EXTERNAL_FG_TIER;
        self.swap_chain = Some(SwapChain::adopt_external(
            swapchain,
            format,
            desc.BufferCount,
        ));
        self.format = format;
        self.buffer_count = desc.BufferCount;
        self.width = desc.Width.max(1);
        self.height = desc.Height.max(1);
        let buffer_count = match self.refresh_back_buffers(device) {
            Ok(count) => count,
            Err(error) => {
                self.state.mark_lost();
                return Err(error);
            }
        };
        self.state.finish_resize()?;
        self.generation = self.generation.wrapping_add(1);
        evidence(format!(
            "[dx12-fg] surface adopted external FI swapchain: {}x{} fmt={} buffers={buffer_count} \
             tier={tier}",
            self.width,
            self.height,
            self.format.dxgi().0
        ));
        Ok(())
    }

    /// Release the surface-created swapchain ahead of an external (FFX) FI swapchain create.
    ///
    /// DXGI allows only one flip-model swapchain to drive a window's presentation at a time, and
    /// FFX's `ffxCreateContextDescFrameGenerationSwapChainForHwndDX12` returns a runtime error
    /// while a competing flip-model swapchain is alive on the same HWND (measured: the offscreen
    /// FG probe, which has no surface swapchain, succeeds; the live surface failed until this
    /// release was added). The oracle's ForHwnd path replaces `s->swapChain`, so releasing first is
    /// the same end state.
    ///
    /// The surface is left without a swapchain but keeps its size/format/state; on a failed attach
    /// [`Self::restore_created_swapchain`] rebuilds the surface-owned one. The caller must be at a
    /// GPU-idle point and no back buffer may be acquired.
    pub fn release_swapchain_for_external(
        &mut self,
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<(), SurfaceError> {
        if self.is_external_swapchain() {
            return Err(SurfaceError::ExternalSwapChain {
                operation: "release a swapchain owned by AMD Frame Generation",
            });
        }
        if matches!(self.state, SurfaceState::Closed | SurfaceState::Lost) {
            return Err(self.state.wrong_state("release_swapchain_for_external"));
        }
        if self.state.acquired_index().is_some() {
            return Err(self.state.wrong_state("release_swapchain_for_external"));
        }
        let drained = match self.drain_gpu(device, timeout) {
            Ok(drained) => drained,
            Err(error) => {
                self.state.mark_lost();
                return Err(error);
            }
        };
        if let Err(error) = self.wait_present_fences(device, timeout) {
            self.state.mark_lost();
            return Err(error);
        }
        if let Some(old) = &self.swap_chain {
            old.unbind_composition();
        }
        self.swap_chain = None;
        release_back_buffers(&drained, &mut self.back_buffers, &mut self.fences);
        evidence(
            "[dx12-fg] surface released its created swapchain before the FFX ForHwnd create \
             (one flip-model swapchain per HWND)",
        );
        Ok(())
    }

    /// Whether the current swapchain was created outside this layer (AMD Frame Generation).
    pub fn is_external_swapchain(&self) -> bool {
        self.swap_chain.as_ref().is_some_and(SwapChain::is_external)
    }

    /// Drop the adopted external swapchain reference without creating a replacement.
    ///
    /// The caller must already be GPU-idle and hold no acquired back buffer (configure detach
    /// drains first; teardown releases the buffers). The FI swapchain object stays alive as long as
    /// the FG runtime holds its own reference; the runtime destroys the contexts — and therefore
    /// its reference — next. Only after that may a surface-owned swapchain be created on the same
    /// HWND (one flip-model swapchain per window).
    pub fn release_external_swapchain(&mut self) -> bool {
        if !self.is_external_swapchain() {
            return false;
        }
        self.swap_chain = None;
        evidence(
            "[dx12-fg] surface dropped its adopted FI swapchain reference (FG contexts destroy next)",
        );
        true
    }

    /// Release an adopted FI swapchain and rebuild a surface-owned swapchain at the current
    /// size/format.
    ///
    /// This is the detach half of [`Self::adopt_external_swapchain`] and must run **before** the FG
    /// contexts are destroyed (their lifetime owns the FI swapchain). The queue and present fences
    /// are drained first, then the surface-owned swapchain is recreated and its back buffers
    /// fetched, so a following `configure` of the same size can take its `Unchanged` path safely.
    pub fn restore_created_swapchain(
        &mut self,
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<(), SurfaceError> {
        if !self.is_external_swapchain() {
            // A failed external attach may have released the surface swapchain already; rebuild it
            // so the caller's fallback is the surface-owned present path, not a swapchain-less
            // surface.
            if self.swap_chain.is_some() {
                return Ok(());
            }
            if matches!(self.state, SurfaceState::Closed | SurfaceState::Lost) {
                return Err(self.state.wrong_state("restore_created_swapchain"));
            }
            let drained = match self.drain_gpu(device, timeout) {
                Ok(drained) => drained,
                Err(error) => {
                    self.state.mark_lost();
                    return Err(error);
                }
            };
            let width = self.width;
            let height = self.height;
            let format = self.format;
            if let Err(error) = self.recreate(device, width, height, format, &drained) {
                self.state.mark_lost();
                return Err(error);
            }
            let buffer_count = match self.refresh_back_buffers(device) {
                Ok(count) => count,
                Err(error) => {
                    self.state.mark_lost();
                    return Err(error);
                }
            };
            self.generation = self.generation.wrapping_add(1);
            evidence(format!(
                "[dx12-fg] surface recreated its swapchain after a failed FI attach: {}x{} fmt={} \
                 buffers={buffer_count}",
                self.width,
                self.height,
                self.format.dxgi().0
            ));
            return Ok(());
        }
        if matches!(self.state, SurfaceState::Closed | SurfaceState::Lost) {
            return Err(self.state.wrong_state("restore_created_swapchain"));
        }
        let released = self.state.begin_resize()?;
        if let Some(index) = released {
            evidence(format!(
                "configureSurface: releasing acquired backbuffer idx={index} before FG detach"
            ));
            let hr = self.swap_chain_ref()?.present(PresentParams {
                sync_interval: 0,
                flags: 0,
            });
            if hr != 0 {
                diag!(
                    Level::Debug,
                    "configureSurface: FG detach release present returned {}",
                    hr_text(hr)
                );
            }
        }
        let drained = match self.drain_gpu(device, timeout) {
            Ok(drained) => drained,
            Err(error) => {
                self.state.mark_lost();
                return Err(error);
            }
        };
        if let Err(error) = self.wait_present_fences(device, timeout) {
            self.state.mark_lost();
            return Err(error);
        }
        self.swap_chain = None;
        release_back_buffers(&drained, &mut self.back_buffers, &mut self.fences);
        let width = self.width;
        let height = self.height;
        let format = self.format;
        if let Err(error) = self.recreate(device, width, height, format, &drained) {
            self.state.mark_lost();
            return Err(error);
        }
        let buffer_count = match self.refresh_back_buffers(device) {
            Ok(count) => count,
            Err(error) => {
                self.state.mark_lost();
                return Err(error);
            }
        };
        self.state.finish_resize()?;
        self.generation = self.generation.wrapping_add(1);
        evidence(format!(
            "[dx12-fg] surface restored created swapchain: {}x{} fmt={} buffers={buffer_count}",
            self.width,
            self.height,
            self.format.dxgi().0
        ));
        Ok(())
    }

    fn ensure_rtv_heap(&mut self, device: &Device) -> Result<(), SurfaceError> {
        if self.rtv_heap.is_none() {
            let heap = DescriptorHeap::create(
                device,
                DescriptorHeapType::Rtv,
                PERSISTENT_RTV_HEAP_SLOTS,
                false,
            )?;
            self.rtv_heap = Some(heap);
        }
        Ok(())
    }

    /// `GetBuffer` every back buffer and create its persistent RTV (oracle `:853-879`).
    fn refresh_back_buffers(&mut self, device: &Device) -> Result<u32, SurfaceError> {
        let count = self.swap_chain_ref()?.buffer_count();
        if count == 0 {
            return Err(SurfaceError::BackBufferIndex { index: 0, count });
        }
        self.ensure_rtv_heap(device)?;
        let mut buffers = Vec::with_capacity(count as usize);
        for index in 0..count {
            let resource = self.swap_chain_ref()?.get_buffer(index).map_err(|error| {
                map_swap_chain_error(device, "configureSurface: GetBuffer", error)
            })?;
            let rtv = self
                .rtv_heap
                .as_ref()
                .ok_or(SurfaceError::NotConfigured)?
                .cpu_handle(HeapSlot::new(index))?;
            // SAFETY: the resource is live and `rtv` is a slot inside this surface's RTV heap;
            // a null view description means "use the resource format", exactly like the
            // oracle's CreateRenderTargetView(backBuffer, nullptr, rtv).
            unsafe {
                device
                    .raw_device()
                    .CreateRenderTargetView(&resource, None, rtv);
            }
            buffers.push(BackBuffer { resource, rtv });
        }
        self.back_buffers = buffers;
        self.fences.reset(count);
        self.buffer_count = count;
        Ok(count)
    }

    // -- acquire / present -------------------------------------------------

    /// Acquire the next back buffer, waiting on its per-buffer submit fence if the GPU has not
    /// finished with it yet (`acquireSurface`, `:887-951`).
    ///
    /// The returned borrow must be dropped before [`Self::present`]; that is the compile-time
    /// half of the acquire/present state machine.
    pub fn acquire(
        &mut self,
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<Acquired<'_>, SurfaceError> {
        if !self.state.can_acquire() {
            return Err(match self.state {
                SurfaceState::Created => SurfaceError::NotConfigured,
                state => state.wrong_state("acquire"),
            });
        }
        let count = self.back_buffers.len() as u32;
        if count == 0 {
            return Err(SurfaceError::NotConfigured);
        }
        let index = self.swap_chain_ref()?.current_back_buffer_index();
        if index >= count {
            return Err(SurfaceError::BackBufferIndex { index, count });
        }

        let needed = self.fences.submit_value(index);
        if needed > 0 {
            let completed = device.fence().get_completed();
            if completed < needed {
                evidence(format!(
                    "acquireSurface: wait fence idx={} needed={} cv={}",
                    index, needed, completed
                ));
                if let Err(error) = device.fence().wait(needed, timeout) {
                    return Err(map_fence_error(device, index, needed, error));
                }
            }
        }

        self.state.try_acquire(index)?;
        // The oracle syncs `lastBlitIndex` here so a readback that runs while the game renders
        // directly to the swapchain reads this frame, not the previous blit (`:945-949`).
        self.last_blit_index = Some(index);
        Ok(Acquired {
            index,
            resource: &self.back_buffers[index as usize].resource,
        })
    }

    /// Signal the surface fence on the render queue and wait for it.
    ///
    /// This is the oracle's `deviceWaitIdle` shape: hand out a fresh fence value, signal it on
    /// the queue (so it orders after every prior submit/present), then wait. `Device::wait_idle`
    /// alone only waits values already handed out — before the first submit that is 0 and it
    /// returns immediately, which is exactly how a Present could stay in flight while the old
    /// back buffers were released (validation ERROR 921).
    fn drain_gpu_raw(&self, timeout: Option<Duration>) -> Result<DrainedQueue, GpuError> {
        let value = self.gpu_fence.signal_next(&self.queue)?;
        self.gpu_fence.wait(value, timeout)?;
        Ok(DrainedQueue)
    }

    fn drain_gpu(
        &self,
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<DrainedQueue, SurfaceError> {
        self.drain_gpu_raw(timeout)
            .map_err(|error| surface_gpu_error(device, "surface drain", error))
    }

    /// Wait every display-controller/present fence recorded by [`Self::present`].
    fn wait_present_fences(
        &self,
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<(), SurfaceError> {
        let value = self.fences.max_present();
        if value == 0 {
            return Ok(());
        }
        self.gpu_fence
            .wait(value, timeout)
            .map_err(|error| surface_gpu_error(device, "surface present fence", error))
    }

    /// Present the acquired back buffer.
    ///
    /// `vsync=true` uses the configured [`PresentMode`](crate::PresentMode)'s 26.4 DXGI table
    /// (`FIFO -> Present(1, 0)`, `MAILBOX -> Present(1, DO_NOT_WAIT)`); `vsync=false` is the
    /// explicit immediate override (`Present(0, ALLOW_TEARING)` when the swapchain allowed it).
    /// [`Self::vsync`] returns the configured mode's default. A non-device-lost `Present`
    /// failure is reported through [`PresentOutcome::status`] and `suboptimal` (the oracle
    /// logged and continued); device loss is [`SurfaceError::DeviceLost`]. A mailbox
    /// `StillDrawing` result is reported as [`PresentStatus::Skipped`] and is not suboptimal.
    pub fn present(
        &mut self,
        device: &Device,
        vsync: bool,
    ) -> Result<PresentOutcome, SurfaceError> {
        let released_index = self.state.begin_present()?;
        let params = if vsync {
            self.present_mode.present_params(self.allow_tearing())
        } else {
            PresentMode::Immediate.present_params(self.allow_tearing())
        };
        let hr = self.swap_chain_ref()?.present(params);
        let status = match classify_present(hr) {
            PresentHr::Ok => {
                self.suboptimal = false;
                diag!(
                    Level::Debug,
                    "presentSurface: ok (syncInterval={})",
                    params.sync_interval
                );
                PresentStatus::Presented
            }
            PresentHr::StillDrawing => {
                // Mailbox semantics: the frame was dropped because the display is still
                // consuming the previous one. Keep the surface healthy; do not mark it
                // suboptimal (a reconfigure would not help).
                diag!(
                    Level::Debug,
                    "presentSurface: WAS_STILL_DRAWING (mailbox frame dropped)"
                );
                PresentStatus::Skipped
            }
            PresentHr::Occluded => {
                self.suboptimal = true;
                evidence("presentSurface: OCCLUDED (window fully occluded) -> suboptimal");
                PresentStatus::Occluded
            }
            PresentHr::ModeChanged => {
                self.suboptimal = true;
                evidence("presentSurface: MODE_CHANGED -> suboptimal");
                PresentStatus::ModeChanged
            }
            PresentHr::Failed(hr) => {
                if redstone_diag::dred::is_device_lost_hr(hr) {
                    self.state.mark_lost();
                    let report = device.report_device_lost("presentSurface", hr);
                    return Err(SurfaceError::DeviceLost {
                        site: "presentSurface",
                        hr,
                        report,
                    });
                }
                self.suboptimal = true;
                evidence(format!("presentSurface: FAILED {}", hr_text(hr)));
                PresentStatus::Failed(hr)
            }
        };

        // Record a present fence for the released back buffer. The oracle's async presenter
        // does this with `signalQueueFence()` after Present; doing it synchronously here keeps
        // the sync path safe as well: configure/teardown/Drop wait these values before dropping
        // any back-buffer reference (validation ERROR 921 is a final-release of a buffer still
        // referenced by in-flight GPU work on the queue).
        match self.gpu_fence.signal_next(&self.queue) {
            Ok(value) => {
                if let Some(index) = released_index {
                    if let Err(error) = self.fences.record_present(index, value) {
                        diag!(
                            Level::Warn,
                            "presentSurface: present fence record failed: {}",
                            error
                        );
                    }
                }
            }
            Err(error) if error.is_device_lost() => {
                self.state.mark_lost();
                return Err(surface_gpu_error(
                    device,
                    "presentSurface: present fence",
                    error,
                ));
            }
            Err(error) => {
                diag!(
                    Level::Warn,
                    "presentSurface: present fence signal failed: {}",
                    error
                );
            }
        }

        self.present_count = self.present_count.wrapping_add(1);
        self.last_presented_index = released_index;
        if self.present_count % 30 == 0 {
            evidence(format!(
                "presentSurface: idx={} sync={} flags={} tearing={} suboptimal={}",
                released_index.unwrap_or(0),
                params.sync_interval,
                params.flags,
                u8::from(self.allow_tearing()),
                u8::from(self.suboptimal)
            ));
        }
        Ok(PresentOutcome {
            released_index,
            status,
            suboptimal: self.suboptimal,
            sync_interval: params.sync_interval,
            flags: params.flags,
        })
    }

    /// Record the queue-fence value of the frame that wrote the acquired back buffer.
    ///
    /// This is the W2 command layer's handoff after `ExecuteCommandLists` + `Signal`
    /// (`submitCommandList` `dx12_device.cpp:2813-2824`). The next acquire of this index waits
    /// for it.
    pub fn note_submitted(&mut self, fence_value: u64) -> Result<(), SurfaceError> {
        match self.state.acquired_index() {
            Some(index) => self.fences.record_submit(index, fence_value),
            None => Err(self.state.wrong_state("note_submitted")),
        }
    }

    /// Signal and record the surface present fence for the last presented back buffer.
    ///
    /// [`Self::present`] already does this on the synchronous path. The W6 async presenter can
    /// call it after a Present it performs itself. The value is on the surface's own fence (not
    /// the device command fence), so [`Self::teardown`]/`Drop` can always wait it without a
    /// `Device` reference and without mixing values from two different fences.
    pub fn note_presented(&mut self, device: &Device) -> Result<u64, SurfaceError> {
        let index = self
            .last_presented_index
            .ok_or_else(|| self.state.wrong_state("note_presented"))?;
        let value = self
            .gpu_fence
            .signal_next(&self.queue)
            .map_err(|error| surface_gpu_error(device, "note_presented: present fence", error))?;
        self.fences.record_present(index, value)?;
        Ok(value)
    }

    /// Order against the queue and the display controller, then report the back-buffer index a
    /// presented-frame capture should read.
    ///
    /// This is the oracle's index selection (`jni_bridge_p5.cpp:699-715` and `:554-575`): the
    /// acquired buffer (`currentImageIndex`) first, then the last presented buffer (the oracle's
    /// `lastBlitIndex`, which `acquireSurface` syncs at acquire, `dx12_surface.cpp:945-949`), then
    /// the swapchain's current index. Preferring the last *presented* index over a stale last-blit
    /// value is the same observable choice: a successful [`Self::present`] releases the index that
    /// acquire recorded.
    ///
    /// The two waits are the capture's ordering contract. `drain_gpu` signals and waits the
    /// surface's own queue fence, which is ordered after every prior submit **and** Present, and
    /// [`Self::wait_present_fences`] waits the display-controller values [`Self::present`]
    /// recorded, so a capture cannot copy a buffer while the presentation path is still rotating
    /// it. Both waits are idempotent and do not touch the device's command-layer fence values.
    pub fn capture_presented_index(
        &self,
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<u32, SurfaceError> {
        if matches!(self.state, SurfaceState::Closed | SurfaceState::Lost) {
            return Err(self.state.wrong_state("capture"));
        }
        let count = self.back_buffers.len() as u32;
        if count == 0 {
            return Err(SurfaceError::NotConfigured);
        }
        self.drain_gpu(device, timeout)?;
        self.wait_present_fences(device, timeout)?;
        if let Some(index) = self.acquired_index() {
            return Ok(index);
        }
        if let Some(index) = self.last_presented_index.or(self.last_blit_index) {
            if index < count {
                return Ok(index);
            }
        }
        let index = self.swap_chain_ref()?.current_back_buffer_index();
        if index >= count {
            return Err(SurfaceError::BackBufferIndex { index, count });
        }
        Ok(index)
    }

    /// The largest present fence recorded so far; teardown waits for it.
    pub fn pending_present_fence(&self) -> u64 {
        self.fences.max_present()
    }

    /// Wait for device idle and the display-controller present fences, then release the back
    /// buffers (`destroySurface`, `dx12_surface.cpp:1834-1872`).
    ///
    /// Deferred deletion (`flushPendingDeletes`) belongs to the W2 lifetime layer; this method
    /// only guarantees that the swapchain's buffers are no longer referenced.
    pub fn teardown(
        &mut self,
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<(), SurfaceError> {
        evidence(format!(
            "destroySurface: enter surface={:p}",
            self as *const Self
        ));
        if self.state == SurfaceState::Closed {
            return Ok(());
        }
        let drained = self.drain_gpu(device, timeout)?;
        self.wait_present_fences(device, timeout)?;
        // Only mark the surface closed once the GPU and display controller are both done; a
        // failed wait leaves it live so the caller can retry teardown.
        self.state.begin_teardown()?;
        if let Some(swap_chain) = &self.swap_chain {
            swap_chain.unbind_composition();
        }
        release_back_buffers(&drained, &mut self.back_buffers, &mut self.fences);
        evidence(format!(
            "destroySurface: done surface={:p}",
            self as *const Self
        ));
        Ok(())
    }

    // -- accessors ---------------------------------------------------------

    /// The window this surface presents to.
    pub const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Current width.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Current height.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The format the swapchain was actually created with (after the HDR/SDR fallback).
    pub const fn format(&self) -> SwapChainFormat {
        self.format
    }

    /// Whether the surface presents HDR10.
    pub const fn is_hdr(&self) -> bool {
        self.format.is_hdr()
    }

    /// The resolved HDR configuration.
    pub const fn hdr_config(&self) -> HdrConfig {
        self.hdr
    }

    /// Apply a new `dx12SetHdrConfig` push.
    ///
    /// The swapchain format cannot change in place: the next [`Self::configure`] re-runs the
    /// decision, sees the format change and recreates the swapchain. The decision cache is
    /// invalidated immediately so a config push is not masked by the 2 s TTL.
    pub fn set_hdr_config(&mut self, hdr: HdrConfig) {
        if hdr == self.hdr {
            return;
        }
        self.hdr = hdr;
        self.hdr_cache.invalidate();
        self.hdr.log();
    }

    /// The configured present mode.
    pub const fn present_mode(&self) -> PresentMode {
        self.present_mode
    }

    /// The default `vsync` argument for [`Self::present`] at the configured mode.
    pub const fn vsync(&self) -> bool {
        self.present_mode.vsync()
    }

    /// Whether the swapchain was created with `ALLOW_TEARING`.
    pub fn allow_tearing(&self) -> bool {
        self.swap_chain
            .as_ref()
            .is_some_and(SwapChain::allow_tearing)
    }

    /// The tier that succeeded (`COMPOSITION` for the DComp fallback).
    pub fn tier(&self) -> Option<&'static str> {
        self.swap_chain.as_ref().map(SwapChain::tier)
    }

    /// The current lifecycle state.
    pub const fn state(&self) -> SurfaceState {
        self.state
    }

    /// How many times the swapchain/back buffers have been configured.
    pub const fn generation(&self) -> u32 {
        self.generation
    }

    /// Whether the last present marked the surface suboptimal (occluded/mode change/failure).
    pub const fn is_suboptimal(&self) -> bool {
        self.suboptimal
    }

    /// The index of the back buffer acquired this frame (`None` between present and acquire).
    pub const fn acquired_index(&self) -> Option<u32> {
        self.state.acquired_index()
    }

    /// The last index a blit/acquire targeted; readback helpers fall back to it.
    pub const fn last_blit_index(&self) -> Option<u32> {
        self.last_blit_index
    }

    /// The raw COM pointer of the acquired back buffer, or 0 (`getBackBufferHandle`
    /// `dx12_surface.cpp:962-968`).
    pub fn back_buffer_handle(&self) -> usize {
        self.acquired_back_buffer()
            .map(|resource| resource.as_raw() as usize)
            .unwrap_or(0)
    }

    /// Back-buffer count fetched by the last configure.
    pub fn buffer_count(&self) -> u32 {
        self.back_buffers.len() as u32
    }

    /// The raw swapchain, when it exists.
    pub fn swap_chain(&self) -> Option<&IDXGISwapChain3> {
        self.swap_chain.as_ref().map(SwapChain::raw)
    }

    /// The raw swapchain wrapper (tier/flags/format).
    pub fn swap_chain_state(&self) -> Option<&SwapChain> {
        self.swap_chain.as_ref()
    }

    /// The acquired back-buffer resource, if any.
    pub fn acquired_back_buffer(&self) -> Option<&ID3D12Resource> {
        self.acquired_index()
            .and_then(|index| self.back_buffer(index))
    }

    /// One back-buffer resource by index (created by configure).
    pub fn back_buffer(&self, index: u32) -> Option<&ID3D12Resource> {
        self.back_buffers
            .get(index as usize)
            .map(|buffer| &buffer.resource)
    }

    /// The persistent RTV for one back buffer (W3 blit/HUD target).
    pub fn rtv_handle(&self, index: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        self.back_buffers
            .get(index as usize)
            .map(|buffer| buffer.rtv)
    }

    /// The per-buffer fence tables.
    pub const fn fences(&self) -> &BufferFences {
        &self.fences
    }

    fn swap_chain_ref(&self) -> Result<&SwapChain, SurfaceError> {
        self.swap_chain.as_ref().ok_or(SurfaceError::NotCreated)
    }
}

impl Drop for Surface {
    /// Last-resort drain for a surface dropped without [`Surface::teardown`].
    ///
    /// `Drop` runs before the fields are released, so signalling and waiting the surface fence
    /// here prevents the back-buffer `ID3D12Resource` fields from being final-released while a
    /// submit or Present is still in flight (validation ERROR 921). A normal lifecycle calls
    /// `teardown`, which drains first and clears the buffers, so this is a no-op; the wait is
    /// bounded so a lost device cannot hang the process.
    fn drop(&mut self) {
        if self.back_buffers.is_empty() || self.state == SurfaceState::Closed {
            return;
        }
        match self.drain_gpu_raw(Some(DEFAULT_WAIT_TIMEOUT)) {
            Ok(drained) => {
                let _ = release_back_buffers(&drained, &mut self.back_buffers, &mut self.fences);
                evidence(
                    "destroySurface: drop drained in-flight work before releasing back buffers",
                );
            }
            Err(error) => {
                // The device is lost or the wait timed out; there is no safe order left, so
                // release and let the process continue rather than hang in Drop.
                self.back_buffers.clear();
                self.fences.reset(0);
                evidence(format!(
                    "destroySurface: drop drain failed ({}); releasing back buffers anyway",
                    error
                ));
            }
        }
    }
}

/// Run the HDR decision through the oracle's 2 s cache and log the decision line once per miss.
fn choose_and_log(
    hdr: &HdrConfig,
    hwnd: HWND,
    cache: &mut HdrFormatCache,
    now_ms: u64,
) -> HdrDecision {
    let key = hwnd.0 as usize;
    if let Some(decision) = cache.get(key, now_ms) {
        return decision.clone();
    }
    // `hdr=0` never probes the display (the oracle returns before hdrDetectOutput).
    let detection = if hdr.mode.requests_hdr() {
        detect_output(hwnd).map_err(|error| error.to_string())
    } else {
        Err(String::new())
    };
    let decision = choose_format(hdr, !hwnd.is_invalid(), detection);
    evidence(format!("[dx12-hdr] {}", decision.note));
    cache.put(key, now_ms, decision.clone());
    decision
}

/// The present-mode ordinals Java should advertise (`dx12SurfacePresentModes`).
///
/// 26.4's DXGI surface advertises `IMMEDIATE` only when the swapchain was created with
/// `ALLOW_TEARING`; `MAILBOX` and `FIFO` are always present.
pub const fn supported_present_modes(allow_tearing: bool) -> &'static [i32] {
    PresentMode::supported_ordinals(allow_tearing)
}

/// The format-change diagnostic helper for callers that only track formats.
pub fn format_change_recreates_swapchain(current: SwapChainFormat, next: SwapChainFormat) -> bool {
    current != next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::GpuError;
    use crate::swapchain::{
        DXGI_ERROR_WAS_STILL_DRAWING, DXGI_STATUS_MODE_CHANGED, DXGI_STATUS_OCCLUDED,
        PRESENT_ALLOW_TEARING, PRESENT_DO_NOT_WAIT,
    };

    #[test]
    fn surface_config_defaults_match_the_shipped_surface_profile() {
        let config = SurfaceConfig::new(HWND::default(), 1280, 720);
        assert_eq!(config.buffer_count, SURFACE_BUFFER_COUNT);
        assert_eq!(config.present_mode, PresentMode::Fifo);
        assert_eq!(config.hdr, HdrConfig::OFF);
        assert_eq!((config.width, config.height), (1280, 720));
    }

    #[test]
    fn acquire_present_cycle_rotates_through_the_state_machine() {
        let mut state = SurfaceState::Idle;
        assert!(state.can_acquire());
        state.try_acquire(2).unwrap();
        assert_eq!(state, SurfaceState::Acquired { index: 2 });
        assert_eq!(state.acquired_index(), Some(2));
        assert!(!state.can_acquire());
        assert_eq!(state.begin_present().unwrap(), Some(2));
        assert_eq!(state, SurfaceState::Presented);
        assert!(state.can_acquire());
        state.try_acquire(3).unwrap();
        assert_eq!(state.acquired_index(), Some(3));
    }

    #[test]
    fn double_acquire_is_rejected_until_present() {
        let mut state = SurfaceState::Idle;
        state.try_acquire(0).unwrap();
        let error = state.try_acquire(1).unwrap_err();
        assert!(matches!(
            error,
            SurfaceError::WrongState {
                operation: "acquire",
                state: SurfaceState::Acquired { index: 0 }
            }
        ));
        state.begin_present().unwrap();
        assert!(state.try_acquire(1).is_ok());
    }

    #[test]
    fn present_without_acquire_is_a_legal_empty_flip() {
        let mut state = SurfaceState::Idle;
        assert_eq!(state.begin_present().unwrap(), None);
        assert_eq!(state, SurfaceState::Presented);
        let mut created = SurfaceState::Created;
        assert!(matches!(
            created.begin_present(),
            Err(SurfaceError::NotConfigured)
        ));
        let mut resizing = SurfaceState::Resizing;
        assert!(matches!(
            resizing.begin_present(),
            Err(SurfaceError::WrongState {
                operation: "present",
                ..
            })
        ));
    }

    #[test]
    fn resize_from_acquired_returns_the_buffer_to_release() {
        let mut state = SurfaceState::Acquired { index: 1 };
        assert_eq!(state.begin_resize().unwrap(), Some(1));
        assert_eq!(state, SurfaceState::Resizing);
        assert!(!state.can_acquire());
        assert!(state.try_acquire(0).is_err());
        state.finish_resize().unwrap();
        assert_eq!(state, SurfaceState::Idle);

        let mut presented = SurfaceState::Presented;
        assert_eq!(presented.begin_resize().unwrap(), None);
        presented.finish_resize().unwrap();
        let mut idle = SurfaceState::Idle;
        assert_eq!(idle.begin_resize().unwrap(), None);
    }

    #[test]
    fn lost_and_closed_states_reject_lifecycle_operations() {
        let mut lost = SurfaceState::Lost;
        assert!(!lost.can_acquire());
        assert!(lost.begin_present().is_err());
        assert!(lost.begin_resize().is_err());
        // Teardown is the one legal escape from Lost: the COM objects must still be released.
        assert!(lost.begin_teardown().is_ok());
        assert_eq!(lost, SurfaceState::Closed);

        let mut closed = SurfaceState::Closed;
        assert!(closed.begin_teardown().is_err());
        assert!(closed.begin_present().is_err());
        assert!(closed.begin_resize().is_err());

        let mut live = SurfaceState::Presented;
        assert!(live.begin_teardown().is_ok());
        assert_eq!(live, SurfaceState::Closed);
        live.mark_lost();
        assert_eq!(live, SurfaceState::Lost);
    }

    #[test]
    fn resize_guards_match_the_oracle() {
        assert_eq!(resize_decision(0, 720, 1280, 720), ResizeDecision::ZeroSize);
        assert_eq!(
            resize_decision(1280, 0, 1280, 720),
            ResizeDecision::ZeroSize
        );
        // Width unchanged and more than double the old height: bad framebuffer sample.
        assert_eq!(
            resize_decision(854, 1048, 854, 480),
            ResizeDecision::InvalidHeight
        );
        // Exactly double is accepted by the oracle's `>` comparison.
        assert_eq!(resize_decision(854, 960, 854, 480), ResizeDecision::Proceed);
        // A width change is always accepted, even with a large height.
        assert_eq!(
            resize_decision(1280, 2000, 854, 480),
            ResizeDecision::Proceed
        );
        assert_eq!(
            resize_decision(1280, 720, 1280, 720),
            ResizeDecision::Proceed
        );
        assert_eq!(resize_decision(1280, 720, 0, 0), ResizeDecision::Proceed);
    }

    #[test]
    fn configure_action_uses_resizebuffers_for_the_normal_size_change() {
        // A format change recreates, even when the size also changed.
        assert_eq!(
            configure_action(true, false, false),
            ConfigureAction::Recreate
        );
        assert_eq!(
            configure_action(true, true, true),
            ConfigureAction::Recreate
        );
        // The first configure at the creation size only fetches the back buffers.
        assert_eq!(
            configure_action(false, true, true),
            ConfigureAction::RefreshOnly
        );
        // A second configure with the same size is a no-op.
        assert_eq!(
            configure_action(false, false, true),
            ConfigureAction::Unchanged
        );
        // The normal WM_SIZE path must use ResizeBuffers, not the recreate fallback.
        assert_eq!(
            configure_action(false, false, false),
            ConfigureAction::ResizeBuffers
        );
        assert_eq!(
            configure_action(false, true, false),
            ConfigureAction::ResizeBuffers
        );
    }

    #[test]
    fn buffer_fences_rotate_submit_and_present_values_per_buffer() {
        let mut fences = BufferFences::new(4);
        assert_eq!(fences.count(), 4);
        assert_eq!(fences.submit_value(0), 0);
        assert_eq!(fences.max_present(), 0);
        fences.record_submit(0, 11).unwrap();
        fences.record_submit(1, 12).unwrap();
        fences.record_present(0, 20).unwrap();
        fences.record_present(3, 23).unwrap();
        assert_eq!(fences.submit_value(0), 11);
        assert_eq!(fences.submit_value(1), 12);
        assert_eq!(fences.submit_value(2), 0);
        assert_eq!(fences.present_value(0), 20);
        assert_eq!(fences.present_value(3), 23);
        assert_eq!(fences.max_present(), 23);
        // Re-recording the same index replaces the value (the buffer was reused).
        fences.record_submit(0, 31).unwrap();
        assert_eq!(fences.submit_value(0), 31);

        fences.reset(2);
        assert_eq!(fences.count(), 2);
        assert_eq!(fences.submit_value(0), 0);
        assert_eq!(fences.max_present(), 0);

        fences.record_submit(0, 5).unwrap();
        fences.clear();
        assert_eq!(fences.submit_value(0), 0);
    }

    #[test]
    fn buffer_fences_reject_out_of_range_indices() {
        let mut fences = BufferFences::new(3);
        let submit = fences.record_submit(3, 9).unwrap_err();
        assert!(matches!(
            submit,
            SurfaceError::BackBufferIndex { index: 3, count: 3 }
        ));
        let present = fences.record_present(99, 9).unwrap_err();
        assert!(matches!(
            present,
            SurfaceError::BackBufferIndex {
                index: 99,
                count: 3
            }
        ));
        assert_eq!(fences.submit_value(99), 0);
        assert_eq!(fences.present_value(99), 0);
    }

    #[test]
    fn releasing_back_buffers_drops_every_resource_before_a_resize() {
        // The masked-resize bug: `ResizeBuffers` returns DXGI_ERROR_INVALID_CALL while any old
        // back-buffer reference is alive. This test pins the release helper the resize path
        // calls before `ResizeBuffers` (the GPU probe asserts the real call succeeds).
        struct DropProbe<'a>(&'a std::cell::Cell<u32>);
        impl Drop for DropProbe<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }

        let drops = std::cell::Cell::new(0);
        let mut buffers = vec![DropProbe(&drops), DropProbe(&drops), DropProbe(&drops)];
        let mut fences = BufferFences::new(3);
        fences.record_submit(0, 41).unwrap();
        fences.record_present(1, 42).unwrap();

        let released = release_back_buffers(&DrainedQueue, &mut buffers, &mut fences);
        assert_eq!(released, 3);
        assert_eq!(drops.get(), 3, "every resource reference must be dropped");
        assert!(buffers.is_empty());
        assert_eq!(fences.count(), 0);
        assert_eq!(fences.submit_value(0), 0);
        assert_eq!(fences.max_present(), 0);
    }

    #[test]
    fn back_buffer_release_is_gated_on_a_completed_queue_drain() {
        // `release_back_buffers` takes `&DrainedQueue`; only the queue signal+wait path produces
        // that token. This is the compile-time half of the ERROR-921 ordering rule; the runtime
        // half is the GPU probe's validation-layer assertion. The fake drop events pin the
        // required order: drain first, then release the resources.
        struct DropEvent<'a>(&'a std::cell::RefCell<Vec<&'static str>>, &'static str);
        impl Drop for DropEvent<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(self.1);
            }
        }

        let events = std::cell::RefCell::new(Vec::new());
        events.borrow_mut().push("drain");
        let drained = DrainedQueue;
        let mut buffers = vec![DropEvent(&events, "back-buffer")];
        let mut fences = BufferFences::new(1);
        release_back_buffers(&drained, &mut buffers, &mut fences);

        assert_eq!(*events.borrow(), ["drain", "back-buffer"]);
        assert!(buffers.is_empty());
    }

    #[test]
    fn present_params_follow_the_26_4_dxgi_present_table() {
        assert_eq!(
            PresentMode::Immediate.present_params(true),
            PresentParams {
                sync_interval: 0,
                flags: PRESENT_ALLOW_TEARING
            }
        );
        assert_eq!(
            PresentMode::Immediate.present_params(false),
            PresentParams {
                sync_interval: 0,
                flags: 0
            }
        );
        assert_eq!(
            PresentMode::Fifo.present_params(true),
            PresentParams {
                sync_interval: 1,
                flags: 0
            }
        );
        // Mailbox is the 26.4 DO_NOT_WAIT mapping, not a silent FIFO.
        assert_eq!(
            PresentMode::Mailbox.present_params(true),
            PresentParams {
                sync_interval: 1,
                flags: PRESENT_DO_NOT_WAIT
            }
        );
        assert_eq!(supported_present_modes(true), [0, 1, 2]);
        assert_eq!(supported_present_modes(false), [1, 2]);
    }

    #[test]
    fn mailbox_still_drawing_is_a_skipped_frame_not_a_surface_failure() {
        assert_eq!(
            classify_present(DXGI_ERROR_WAS_STILL_DRAWING),
            PresentHr::StillDrawing
        );
        assert_ne!(PresentStatus::Skipped, PresentStatus::Presented);
    }

    #[test]
    fn format_change_forces_a_swapchain_recreate() {
        assert!(!format_change_recreates_swapchain(
            SwapChainFormat::Hdr10,
            SwapChainFormat::Hdr10
        ));
        assert!(format_change_recreates_swapchain(
            SwapChainFormat::Sdr,
            SwapChainFormat::Hdr10
        ));
        assert!(format_change_recreates_swapchain(
            SwapChainFormat::Hdr10,
            SwapChainFormat::Sdr
        ));
    }

    #[test]
    fn present_status_classification_carries_the_dxgi_status_codes() {
        let occluded = classify_present(DXGI_STATUS_OCCLUDED);
        assert_eq!(occluded, PresentHr::Occluded);
        let mode_changed = classify_present(DXGI_STATUS_MODE_CHANGED);
        assert_eq!(mode_changed, PresentHr::ModeChanged);
        let lost = classify_present(0x887A_0005);
        assert_eq!(lost, PresentHr::Failed(0x887A_0005));
        assert_eq!(classify_present(0), PresentHr::Ok);
    }

    #[test]
    fn surface_errors_classify_device_lost_through_every_wrapper() {
        let gpu_lost = GpuError::device_lost(
            "presentSurface",
            0x887A_0006,
            "[dx12-device] DEVICE LOST at presentSurface: hr=HRESULT 0x887A0006".to_owned(),
        );
        assert!(SurfaceError::Gpu(gpu_lost).is_device_lost());
        let fence = SurfaceError::BackBufferFence {
            index: 2,
            needed: 42,
            source: GpuError::device_lost(
                "presentSurface",
                0x887A_0006,
                "[dx12-device] DEVICE LOST at presentSurface: hr=HRESULT 0x887A0006".to_owned(),
            ),
        };
        assert!(fence.is_device_lost());
        assert_eq!(fence.hr(), Some(0x887A_0006));
        let timeout = SurfaceError::BackBufferFence {
            index: 2,
            needed: 42,
            source: GpuError::FenceTimeout {
                value: 42,
                completed: 7,
                timeout_ms: 5_000,
            },
        };
        assert!(!timeout.is_device_lost());
        assert!(
            SurfaceError::WrongState {
                operation: "acquire",
                state: SurfaceState::Created
            }
            .hr()
            .is_none()
        );
    }

    // -----------------------------------------------------------------------
    // GPU probe (lease-gated)
    // -----------------------------------------------------------------------

    /// Create the real device + a hidden window, configure/acquire/present/resize/teardown.
    ///
    /// Ignored by default: it creates a D3D12 device and a DXGI swapchain. Run only under the
    /// factory GPU lease; the exact command is in `renderer/docs/SURFACE.md` §8.
    #[test]
    #[ignore = "creates a D3D12 device + DXGI swapchain; run under the factory GPU lease"]
    fn surface_creation_present_and_resize_require_a_lease() {
        use crate::device::DeviceConfig;

        // Capture the validation-log offset before the debug layer/sink opens for this process,
        // so the final assertion only inspects this probe's messages.
        let validation_offset = validation_log_len();
        // Honour DX12_DEBUG_LAYER/DX12_DEBUG_GPU_VALIDATION/DX12_DRED: a hardcoded
        // `from_flags(false, false, false)` silently ignored the validation environment, so a
        // `DX12_DEBUG_LAYER=1` leased run produced no new `[dx12-val]` session (the validation
        // log tail was from the earlier device/resource probes).
        let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device creation");
        let window = probe_window();
        let mut surface =
            Surface::create(&device, SurfaceConfig::new(window, 64, 64)).expect("surface creation");
        assert_eq!(surface.state(), SurfaceState::Created);

        let configured = surface
            .configure(&device, 64, 64, PresentMode::Fifo)
            .expect("first configure");
        let ConfigureOutcome::Configured {
            buffer_count,
            format_changed,
            ..
        } = configured
        else {
            panic!("first configure must Configured, got {configured:?}");
        };
        assert!(buffer_count >= 2);
        assert!(!format_changed);
        assert_eq!(surface.state(), SurfaceState::Idle);
        assert_eq!(surface.buffer_count(), buffer_count);

        let index = {
            let acquired = surface
                .acquire(&device, Some(Duration::from_secs(5)))
                .expect("acquire");
            assert!(acquired.index() < buffer_count);
            assert_ne!(acquired.raw_handle(), 0);
            acquired.index()
        };
        assert!(surface.rtv_handle(index).is_some());
        let outcome = surface
            .present(&device, true)
            .expect("present must not fail on a live device");
        assert!(!matches!(outcome.status, PresentStatus::Failed(_)));
        assert_eq!(outcome.released_index, Some(index));
        assert!(
            surface.pending_present_fence() > 0,
            "present must record a present fence for the released back buffer"
        );
        assert_eq!(surface.state(), SurfaceState::Presented);

        let resized = surface
            .configure(&device, 96, 48, PresentMode::Fifo)
            .expect("resize configure");
        // Regression guard for the masked-resize bug: a fresh resize must succeed through
        // `ResizeBuffers`. `recreated=true` means the retry path was exhausted (the old
        // back-buffer references were not released) and the probe would pass while hiding it.
        assert!(
            matches!(
                resized,
                ConfigureOutcome::Configured {
                    resized: true,
                    recreated: false,
                    ..
                }
            ),
            "normal resize must succeed through ResizeBuffers without the recreate fallback; \
             got {resized:?}"
        );
        assert_eq!((surface.width(), surface.height()), (96, 48));
        assert_eq!(surface.state(), SurfaceState::Idle);
        assert_eq!(surface.generation(), 2);

        // Acquire + present once more at the new size, then tear down.
        {
            let _acquired = surface
                .acquire(&device, Some(Duration::from_secs(5)))
                .expect("acquire after resize");
        }
        surface
            .present(&device, true)
            .expect("present after resize");
        surface
            .teardown(&device, Some(Duration::from_secs(5)))
            .expect("teardown");
        assert_eq!(surface.state(), SurfaceState::Closed);

        let probe_line = format!(
            "[dx12-surface] surface probe ok: hwnd={:?} tier={} fmt={} hdr={} bbCount={} \
             validation={} dred={} state=closed gpu_work=swapchain-present",
            surface.hwnd(),
            surface.tier().unwrap_or("?"),
            surface.format().dxgi().0,
            u8::from(surface.is_hdr()),
            buffer_count,
            u8::from(device.debug_layer_enabled()),
            u8::from(device.dred_armed())
        );
        // Release the swapchain before the HWND it presents to.
        drop(surface);
        destroy_probe_window(window);

        // Regression guard for the validation layer's ERROR 921: the old back buffers must not
        // be final-released while GPU work (a submit or Present) is still in flight. The check
        // runs after the swapchain/window are gone so it also covers their release path.
        if device.debug_layer_enabled() {
            let appended = validation_log_since(validation_offset)
                .expect("validation log readable after a debug-layer run");
            assert!(
                appended.contains("[val-session] begin"),
                "expected this probe's validation session in the appended log; got:\n{appended}"
            );
            assert!(
                !appended.contains("id=921"),
                "validation layer reported ERROR 921 (back-buffer final-release while GPU work \
                 was in flight); full appended validation log:\n{appended}"
            );
        }

        evidence(probe_line);
    }

    // A minimal hidden window for the GPU probe. The oracle used `createHiddenWindow`
    // (`dx12_device.cpp:1471`); the Rust surface layer does not need a window helper in
    // production (Java supplies the GLFW HWND), so this stays test-only.
    fn probe_window() -> HWND {
        use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
        use windows::Win32::Graphics::Gdi::HBRUSH;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, RegisterClassW, WNDCLASSW,
            WS_OVERLAPPEDWINDOW,
        };

        unsafe extern "system" fn probe_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            // SAFETY: the arguments are the ones user32 passed for this window.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .expect("GetModuleHandleW")
            .into();
        let class_name = windows::core::w!("RedstoneSurfaceProbe");
        let class = WNDCLASSW {
            style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
            lpfnWndProc: Some(probe_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: HBRUSH::default(),
            lpszMenuName: windows::core::PCWSTR::null(),
            lpszClassName: class_name,
        };
        // SAFETY: `class` is fully initialised and outlives the call.
        let _ = unsafe { RegisterClassW(&class) };
        // SAFETY: class name is a static wide string; the instance is live; no parent/menu.
        unsafe {
            CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
                class_name,
                windows::core::w!("Redstone surface probe"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                128,
                128,
                None,
                None,
                Some(instance),
                None,
            )
            .expect("CreateWindowExW")
        }
    }

    fn destroy_probe_window(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        // SAFETY: the handle was returned by CreateWindowExW and is destroyed once.
        let _ = unsafe { DestroyWindow(window) };
    }

    fn validation_log_len() -> u64 {
        std::fs::metadata(redstone_diag::validation_log_path())
            .map(|metadata| metadata.len())
            .unwrap_or(0)
    }

    fn validation_log_since(offset: u64) -> Option<String> {
        let bytes = std::fs::read(redstone_diag::validation_log_path()).ok()?;
        let start = (offset as usize).min(bytes.len());
        Some(String::from_utf8_lossy(&bytes[start..]).into_owned())
    }
}
