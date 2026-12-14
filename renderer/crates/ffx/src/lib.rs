//! AMD FidelityFX SDK 2.4 integration (W5): FSR4 upscaling, Frame Generation, Ray Regeneration,
//! Radiance Caching. The SDK is loaded at runtime from app-local signed DLLs; never vendor binaries.
//!
//! W5.1 implements the `ffx-sys`-style foundation plus FSR4; W5.2-W5.5 add the capture/blit
//! handoff, Frame Generation, Ray Regeneration and Radiance Caching:
//!
//! * [`api`] — the hand-written C ABI (`repr(C)` structs, version/flags/return codes,
//!   `ffxApiGetResourceDX12`), layout-tested against the SDK headers;
//! * [`loader`] — data-driven loading of all five signed Redstone DLLs through the C++ search
//!   order, leaked HMODULEs, `ffxQuery(GetVersions)` / provider-version probes;
//! * [`upscale`] — the FSR4 config/context/output-ring state machine and the dispatch descriptor
//!   port (`fsr4_upscale.cpp:614-996`), with FSR4 activation gated on a live context;
//! * [`framegen`] — the Frame Generation config/status latch, the ForHwnd-first
//!   FrameInterpolation swapchain + FG context (`amd_fg.cpp:1586-1934`), the `PrepareV2`
//!   per-frame descriptor (`:2048-2417`) and the HUD/present-callback decision scaffolding;
//! * [`rayregen`] — Ray Regeneration (denoiser 1.2.1): the signal/config contract, the denoiser
//!   context, the `ffxDispatchDescDenoiser` chain through the SEH guard, honest status text, and
//!   the synthetic prepare/dispatch/readback GPU probe (`fsr_ray_regeneration.cpp:529-2125`);
//! * [`contract`] — the documented FFX **buffer** contract: the 44 B / 12 B / 2 x u32 Radiance
//!   Caching record layouts, the one constructor for an FFX-visible buffer (explicit stride,
//!   `Height == 1` handling, read-back assertions) and its typed rejections;
//! * [`radiance_cache`] — Radiance Caching (NRC 0.9.0): the config contract, the worker-thread
//!   context prewarm, the five provider buffers, honest status, and the synthetic
//!   context/contract/inference/readback probe (`nrc_gi.cpp`, `fsr_radiance_cache.cpp`);
//! * [`motion`] — the shared camera-motion metric and per-stage reset pulse
//!   (`rt_motion_policy.{h,cpp}`, `ngxDlssMotionTakeReset`), owned by [`capture::FrameCapture`];
//! * [`guarded`] — the single MSVC SEH shim every `ffxDispatch` goes through.
//!
//! The frame-capture layer (depth + camera motion vectors) is live in [`capture`]; the shared
//! motion policy currently feeds Radiance Caching, and moving the other temporal stages onto it is
//! W6 capture-placement work. [`upscale::Fsr4Runtime::dispatch`] is usable with caller-owned
//! resources and is exercised by the synthetic GPU probe (`tests/fsr4_gpu.rs`). See
//! `renderer/docs/FFX.md`.

#![deny(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]

pub mod api;
mod barrier;
pub mod capture;
pub mod contract;
pub mod framegen;
pub mod guarded;
pub mod loader;
pub mod motion;
pub mod radiance_cache;
pub mod rayregen;
pub mod trust;
pub mod upscale;

/// Reported when the AMD signed runtime DLLs are missing or unusable.
#[derive(Debug, thiserror::Error)]
pub enum FfxError {
    #[error("FidelityFX runtime not loaded")]
    NotLoaded,
    /// The optional runtime DLL pin (`DX12_FFX_TRUST=enforce`) refused a candidate: its size,
    /// SHA-256 or PE `VS_FIXEDFILEINFO` version does not match the owner-approved manifest, or
    /// the file could not be read/verified. The DLL is **not** loaded. This gate is off by
    /// default; see [`trust::TrustPolicy`].
    #[error("FidelityFX DLL trust check failed for {dll}: {reason}")]
    Trust { dll: &'static str, reason: String },
    /// No candidate path for a required DLL could be loaded.
    #[error(
        "{dll} not found (searched: {searched}); set {env_hint} to the directory containing the \
         signed FidelityFX DLLs"
    )]
    DllNotFound {
        dll: &'static str,
        searched: String,
        env_hint: String,
    },
    /// A candidate loaded, but the module's own `GetModuleFileNameW` path is not the absolute path
    /// the loader asked for. The load is refused (fail closed) instead of falling through to
    /// another search location.
    ///
    /// This is a **load-path identity** check, not a signature/hash/version trust gate: it proves
    /// the module mapped is the file this loader selected, nothing about who built it. Bundle
    /// hashing and Authenticode remain deployment/release checks (`docs/DLL-BUNDLE-NOTICES.md`);
    /// no runtime trust verdict is added by this variant.
    #[error("{dll} load refused: {reason}")]
    LoadPathMismatch { dll: &'static str, reason: String },
    /// The loader DLL loaded but lacks an entry point this port needs.
    #[error("{dll} is missing required export {export}")]
    MissingExport {
        dll: &'static str,
        export: &'static str,
    },
    /// A non-dispatch FFX call returned a non-OK code.
    #[error("{call} failed: {text} ({code})")]
    Api {
        call: &'static str,
        code: u32,
        text: &'static str,
    },
    /// A Win32/DXGI call returned a failing HRESULT (swapchain create/GetBuffer/Present).
    #[error("{call} failed: HRESULT 0x{code:08X}")]
    Hresult { call: &'static str, code: u32 },
    /// `ffxCreateContext` failed. `no provider` means the effect's provider DLL was not found or
    /// is unusable (upscaler or framegen, whichever the library was loaded for).
    #[error("ffxCreateContext failed: {text} ({code})")]
    ContextCreate { code: u32, text: &'static str },
    /// `ffxCreateContext` raised a native exception and the SEH shim caught it.
    ///
    /// The frozen host proved this is reachable: the FG swapchain-wrap provider crashes the
    /// process when it fails (`amd_fg.cpp:1526-1549`). A guarded create turns that into a
    /// disabled feature instead of a lost client.
    #[error("ffxCreateContext raised a native exception (SEH)")]
    ContextCreateCrashed,
    /// `ffxDispatch` returned a non-OK code (not a native exception).
    #[error("ffxDispatch failed: {text} ({code})")]
    Dispatch { code: u32, text: &'static str },
    /// `ffxDispatch` raised a native exception and the SEH shim caught it.
    #[error("ffxDispatch raised a native exception (SEH); FSR4 disabled for this process")]
    DispatchCrashed,
    /// The SEH shim call unwound (a bug in this wrapper, never expected).
    #[error("the SEH dispatch guard panicked; FSR4 disabled for this process")]
    SehGuardPanic,
    /// A caller supplied an impossible size or resource combination.
    #[error("invalid FSR4 argument: {message}")]
    Argument { message: String },
    /// A denoiser guide is a depth-aspect resource (`D32_FLOAT`, `D24_UNORM_S8_UINT`, …). The
    /// provider access-violates on one (`PORTING-MANIFEST-ffx.md` §7), and Rust cannot catch that
    /// outside the SEH shim, so it is rejected before the FFX call.
    #[error(
        "denoiser guide '{role}' is a depth-aspect format (DXGI {format}); guides must be \
         R32_FLOAT / *_FLOAT"
    )]
    DepthGuide { role: &'static str, format: u32 },
    /// An FFX buffer description was rejected by [`contract::BufferContract`]: a zero/one stride,
    /// a resource whose D3D12 `Width` is not the contract allocation, or a description that did
    /// not take the rewritten stride/size (`PORTING-MANIFEST-ffx.md` §7, the stride-1 trap).
    ///
    /// This is always raised **before** `ffxDispatch`: a false-positive dispatch with a wrong
    /// stride does not return an FFX error code, it silently corrupts memory and eventually
    /// removes the device.
    #[error("FFX buffer contract rejected for '{name}': {reason}")]
    BufferContract { name: &'static str, reason: String },
    /// A larger context is required; the caller must wait for the GPU to idle and recreate it.
    #[error("FSR4 context recreate required: {reason}")]
    ContextRecreateRequired { reason: String },
    /// Radiance Caching is not ready yet: the context worker is still compiling (or produced no
    /// context). While the worker is still compiling `ensure` returns `Ok(false)` (no error); this
    /// variant means the configuration cannot become ready, and the native wrapper logs it once and
    /// answers `false` (Java keeps retrying until it latches the stage off).
    #[error("NRC is not ready: {reason}")]
    NrcNotReady { reason: String },
    /// The runtime latched off after a failed create/dispatch.
    #[error("FSR4 is disabled: {reason}")]
    Disabled { reason: String },
}
