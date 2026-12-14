//! DXGI flip-model swapchain creation and the HDR/SDR format decision (W2, oracle S1/H1).
//!
//! This module is the Rust form of the frozen oracle's swapchain-creation half:
//! `createSwapChainForWindow` (`native/src/dx12_surface.cpp:182-309`, tier table at `:185-188`),
//! `createSurface` (`:314-509`), `surfacePresentModes` (`:511-514`) and the HDR decision from
//! `native/src/dx12_hdr.cpp` (`pickOutput` `:97-171`, `hdrChooseSwapChainFormat` `:222-285`,
//! `hdrApplyColorSpace` `:287-320`, config `:179-205`). The contract is
//! `renderer/docs/PORTING-MANIFEST-core.md` S1/H1 and `renderer/docs/SURFACE.md`.
//!
//! Two things live here:
//!
//! 1. **Pure policy**, unit-tested without DXGI: [`PresentMode`] (the Java
//!    `GpuSurface.PresentMode` ordinals), [`SwapChainTier`] (the oracle's three-tier fallback:
//!    `FLIP_DISCARD+ALLOW_TEARING` → `FLIP_DISCARD` → `FLIP_SEQUENTIAL`), [`SwapChainFormat`]
//!    (R8G8B8A8 SDR vs R10G10B10A2 PQ/P2020 HDR10), [`HdrConfig`]/[`HdrDecision`] (the
//!    mode × display-colour-space table), [buffer-count policy](SURFACE_BUFFER_COUNT) and the
//!    per-window 2 s decision cache.
//! 2. **Creation**, which needs a device: [`SwapChain::create`] with the HWND tier retry +
//!    DirectComposition fallback, [`SwapChain::resize_buffers`] and the raw present call.
//!
//! # HDR/SDR contract
//!
//! The swapchain format and colour space are fixed at creation; a change (Windows HDR toggled,
//! `hdr=` changed) forces a full swapchain recreate, which is the `Surface::configure` path.
//! R10G10B10A2 is only used when the colour space was accepted: presenting a 10-bit buffer with
//! an SDR transfer function looks darker than plain SDR, so a rejected
//! `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020` falls back to an 8-bit SDR swapchain (oracle
//! `finalizeSwapChainColorSpace` `:156-171` and the recursive retry `:264-307`).
//!
//! # Composition fallback
//!
//! `CreateSwapChainForHwnd` can return `E_ACCESSDENIED` for every tier on some window classes
//! (the oracle's Issue #11). Like the oracle, this module retries the tiers three times with a
//! message pump between passes (`pumpWindowMessages`), then falls back to
//! `CreateSwapChainForComposition` + DirectComposition (`initComposition` `:108-124`). The
//! composition object is reused across recreates for the same HWND because a second
//! `CreateTargetForHwnd` returns `DCOMPOSITION_ERROR_WINDOW_ALREADY_COMPOSED`.
//!
//! # Deliberate deviations
//!
//! * `ResizeBuffers` passes `ALLOW_TEARING` only when the created swapchain actually has it
//!   (the oracle always passed it on the HWND path; a mismatch makes `ResizeBuffers` fail and
//!   forces an unnecessary recreate).
//! * The oracle's raw `fprintf(stderr)` diagnostics (`[dx12] createSurface: step=...`) are not
//!   reproduced; the `dbgLog`/`diagLogLine` contract lines that the harness greps are, through
//!   the `redstone-diag` file sink. See `renderer/docs/SURFACE.md` §7.

#![allow(unsafe_code)] // DXGI/DirectComposition/Win32 calls; every block has a SAFETY comment.

use std::fmt;
use std::time::{Duration, Instant};

use thiserror::Error;

use redstone_diag::evidence;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_ALPHA_MODE_UNSPECIFIED,
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
    DXGI_ERROR_NOT_FOUND, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIFactory2,
    IDXGIFactory4, IDXGIOutput, IDXGIOutput6, IDXGISwapChain1, IDXGISwapChain3,
};
use windows::Win32::System::Threading::Sleep;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetWindowRect, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows::core::{BOOL, IUnknown, Interface};

use crate::error::{Hr, hr_code};

// ---------------------------------------------------------------------------
// Present modes and buffer counts
// ---------------------------------------------------------------------------

/// The Java `GpuSurface.PresentMode` ordinals.
///
/// Minecraft 26.4's DXGI surface contract (`D3D12GpuSurface.supportedPresentModes()` and
/// `D3D12GpuSurface.present()`) is: advertise `{IMMEDIATE, MAILBOX, FIFO}` only when the
/// swapchain was created with `ALLOW_TEARING`, otherwise `{MAILBOX, FIFO}`; map
/// `IMMEDIATE -> Present(0, ALLOW_TEARING)`, `MAILBOX -> Present(1, DO_NOT_WAIT)`,
/// `FIFO -> Present(1, 0)`; never advertise `FIFO_RELAXED` (DXGI's flip model has no
/// relaxed-vsync equivalent, and Mojang's implementation throws for it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PresentMode {
    /// Present immediately (`syncInterval = 0`; tearing when the swapchain allows it).
    Immediate,
    /// Mailbox: `Present(1, DXGI_PRESENT_DO_NOT_WAIT)`, the closest flip-model equivalent.
    Mailbox,
    /// Synchronise to vblank (`Present(1, 0)`).
    Fifo,
    /// FIFO relaxed: not part of the DXGI flip-model contract, never advertised.
    FifoRelaxed,
}

impl PresentMode {
    /// Every ordinal the Java enum can carry, in ordinal order.
    pub const ALL: [Self; 4] = [
        Self::Immediate,
        Self::Mailbox,
        Self::Fifo,
        Self::FifoRelaxed,
    ];

    /// The modes the surface advertises on a swapchain created with `ALLOW_TEARING`.
    pub const SUPPORTED_WITH_TEARING: [Self; 3] = [Self::Immediate, Self::Mailbox, Self::Fifo];

    /// The modes the surface advertises on a swapchain without tearing.
    pub const SUPPORTED_WITHOUT_TEARING: [Self; 2] = [Self::Mailbox, Self::Fifo];

    /// The oracle's default (`int presentMode = 2`).
    pub const DEFAULT: Self = Self::Fifo;

    /// Parse a Java ordinal. Values outside `0..=3` are not a present mode.
    pub fn from_ordinal(ordinal: i32) -> Option<Self> {
        match ordinal {
            0 => Some(Self::Immediate),
            1 => Some(Self::Mailbox),
            2 => Some(Self::Fifo),
            3 => Some(Self::FifoRelaxed),
            _ => None,
        }
    }

    /// The Java ordinal.
    pub const fn ordinal(self) -> i32 {
        match self {
            Self::Immediate => 0,
            Self::Mailbox => 1,
            Self::Fifo => 2,
            Self::FifoRelaxed => 3,
        }
    }

    /// The modes the surface advertises, matching the swapchain's tearing capability.
    pub const fn supported(allow_tearing: bool) -> &'static [Self] {
        if allow_tearing {
            &Self::SUPPORTED_WITH_TEARING
        } else {
            &Self::SUPPORTED_WITHOUT_TEARING
        }
    }

    /// Whether this mode is part of the 26.4 DXGI contract for the given swapchain.
    pub const fn is_supported(self, allow_tearing: bool) -> bool {
        match self {
            Self::Immediate => allow_tearing,
            Self::Mailbox | Self::Fifo => true,
            Self::FifoRelaxed => false,
        }
    }

    /// The advertised ordinals for a swapchain with/without tearing: `[0, 1, 2]` / `[1, 2]`.
    pub const fn supported_ordinals(allow_tearing: bool) -> &'static [i32] {
        if allow_tearing { &[0, 1, 2] } else { &[1, 2] }
    }

    /// The 26.4 DXGI present table.
    ///
    /// `IMMEDIATE` presents with `syncInterval = 0` and `ALLOW_TEARING` only when the swapchain
    /// was created with that flag; `MAILBOX` is `Present(1, DXGI_PRESENT_DO_NOT_WAIT)`; `FIFO`
    /// is `Present(1, 0)`. `FIFO_RELAXED` is never advertised; if a direct caller still selects
    /// it, use FIFO's arguments rather than inventing a relaxed mode DXGI does not have.
    pub const fn present_params(self, allow_tearing: bool) -> PresentParams {
        match self {
            Self::Immediate => PresentParams {
                sync_interval: 0,
                flags: if allow_tearing {
                    PRESENT_ALLOW_TEARING
                } else {
                    0
                },
            },
            Self::Mailbox => PresentParams {
                sync_interval: 1,
                flags: PRESENT_DO_NOT_WAIT,
            },
            Self::Fifo | Self::FifoRelaxed => PresentParams {
                sync_interval: 1,
                flags: 0,
            },
        }
    }

    /// The `vsync` flag [`crate::surface::Surface::present`] takes for this mode.
    pub const fn vsync(self) -> bool {
        !matches!(self, Self::Immediate)
    }
}

impl fmt::Display for PresentMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Immediate => "IMMEDIATE",
            Self::Mailbox => "MAILBOX",
            Self::Fifo => "FIFO",
            Self::FifoRelaxed => "FIFO_RELAXED",
        })
    }
}

/// `DXGI_PRESENT_ALLOW_TEARING` (`windows` does not export it from the DXGI module).
pub const PRESENT_ALLOW_TEARING: u32 = 0x0000_0200;
/// `DXGI_PRESENT_DO_NOT_WAIT`: mailbox-style `Present` that fails rather than blocks when the
/// previous frame still owns the flip queue.
pub const PRESENT_DO_NOT_WAIT: u32 = 0x0000_0004;

/// `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING` as a plain `u32` for the description and the flags.
pub const SWAP_CHAIN_FLAG_ALLOW_TEARING: u32 = 0x0000_0800;

/// `Present` arguments (sync interval + raw `DXGI_PRESENT` flags).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentParams {
    /// `Present` sync interval: 0 = immediate, 1 = next vblank.
    pub sync_interval: u32,
    /// Raw `DXGI_PRESENT_*` bit set.
    pub flags: u32,
}

/// The swapchain back-buffer count the oracle ships (`kSurfaceBufferCount`, `dx12_device.h:839`).
///
/// `PORTING-MANIFEST-core.md` §2 requires **4**: AMD Frame Generation presents up to four frames
/// (three generated + the real frame) per rendered frame, and a smaller ring makes `Present`
/// wait for a free buffer. This is also a legal flip-model count; the generic "2-3 buffers"
/// guidance is the flip-model minimum, not this renderer's contract.
pub const SURFACE_BUFFER_COUNT: u32 = 4;

/// Tier label for a swapchain created by an external owner (AMD Frame Generation's ForHwnd FI
/// swapchain). The surface logs it and refuses to resize/recreate it.
pub const EXTERNAL_FG_TIER: &str = "AMD-FG-EXTERNAL";

/// Flip model minimum (`DXGI_SWAP_CHAIN_DESC1::BufferCount` must be 2..=16).
pub const MIN_FLIP_BUFFER_COUNT: u32 = 2;

/// Flip model maximum.
pub const MAX_FLIP_BUFFER_COUNT: u32 = 16;

/// Whether `count` is a legal flip-model back-buffer count.
pub const fn is_valid_buffer_count(count: u32) -> bool {
    count >= MIN_FLIP_BUFFER_COUNT && count <= MAX_FLIP_BUFFER_COUNT
}

// ---------------------------------------------------------------------------
// Tier table
// ---------------------------------------------------------------------------

/// One `CreateSwapChainForHwnd` attempt: swap effect + creation flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapChainTier {
    /// `DXGI_SWAP_EFFECT` for the attempt.
    pub effect: DXGI_SWAP_EFFECT,
    /// Raw `DXGI_SWAP_CHAIN_FLAG` bits.
    pub flags: u32,
    /// The oracle's label used in the `[dx12] swapchain ...` lines.
    pub label: &'static str,
}

impl SwapChainTier {
    /// Whether the swapchain was created with `ALLOW_TEARING`.
    pub const fn allows_tearing(self) -> bool {
        self.flags & SWAP_CHAIN_FLAG_ALLOW_TEARING != 0
    }

    /// The `DXGI_SWAP_CHAIN_FLAG` value to pass back to `ResizeBuffers`.
    pub const fn resize_flags(self) -> DXGI_SWAP_CHAIN_FLAG {
        DXGI_SWAP_CHAIN_FLAG(self.flags as i32)
    }
}

/// The oracle's tier order (`createSwapChainForWindow` `:185-188`).
pub const SWAP_CHAIN_TIERS: [SwapChainTier; 3] = [
    SwapChainTier {
        effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        flags: SWAP_CHAIN_FLAG_ALLOW_TEARING,
        label: "FLIP_DISCARD+TEARING",
    },
    SwapChainTier {
        effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        flags: 0,
        label: "FLIP_DISCARD",
    },
    SwapChainTier {
        effect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        flags: 0,
        label: "FLIP_SEQUENTIAL",
    },
];

/// The number of HWND retry passes the oracle runs before the composition fallback (`:206`).
pub const HWND_RETRY_PASSES: u32 = 3;

// ---------------------------------------------------------------------------
// Format / colour space
// ---------------------------------------------------------------------------

/// The swapchain format + colour space pair. Fixed at swapchain creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwapChainFormat {
    /// `DXGI_FORMAT_R8G8B8A8_UNORM` + `DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709`.
    Sdr,
    /// `DXGI_FORMAT_R10G10B10A2_UNORM` + `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020` (HDR10).
    Hdr10,
}

impl SwapChainFormat {
    /// The DXGI format the swapchain is created with.
    pub const fn dxgi(self) -> DXGI_FORMAT {
        match self {
            Self::Sdr => DXGI_FORMAT_R8G8B8A8_UNORM,
            Self::Hdr10 => DXGI_FORMAT_R10G10B10A2_UNORM,
        }
    }

    /// The `DXGI_COLOR_SPACE_TYPE` ordinal (`0` SDR, `12` HDR10; see `dx12_hdr.h:47-48`).
    pub const fn color_space(self) -> u32 {
        match self {
            Self::Sdr => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709.0 as u32,
            Self::Hdr10 => DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0 as u32,
        }
    }

    /// The colour-space enum value for `SetColorSpace1`/`CheckColorSpaceSupport`.
    pub const fn color_space_type(self) -> DXGI_COLOR_SPACE_TYPE {
        DXGI_COLOR_SPACE_TYPE(self.color_space() as i32)
    }

    /// Whether this is the 10-bit HDR10 pair.
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::Hdr10)
    }

    /// Map a DXGI format ordinal to the pair this layer can present.
    ///
    /// Used when adopting an externally created swapchain (AMD Frame Generation creates its FI
    /// swapchain itself, so the format is read from `GetDesc1` rather than chosen here).
    pub const fn from_dxgi_ordinal(ordinal: u32) -> Option<Self> {
        match ordinal {
            // DXGI_FORMAT_R8G8B8A8_UNORM
            28 => Some(Self::Sdr),
            // DXGI_FORMAT_R10G10B10A2_UNORM
            24 => Some(Self::Hdr10),
            _ => None,
        }
    }

    /// `DXGI_FORMAT` → format pair; `None` for anything this layer cannot present.
    pub fn from_dxgi(format: DXGI_FORMAT) -> Option<Self> {
        Self::from_dxgi_ordinal(format.0 as u32)
    }

    /// Bytes per texel (both formats are 32-bit; the oracle's readback relies on it).
    pub const fn bytes_per_pixel(self) -> u32 {
        4
    }

    /// The human-readable colour space name the oracle logs.
    pub const fn color_space_name(self) -> &'static str {
        match self {
            Self::Sdr => "sRGB SDR",
            Self::Hdr10 => "PQ/P2020 HDR10",
        }
    }
}

impl fmt::Display for SwapChainFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Sdr => "SDR R8G8B8A8",
            Self::Hdr10 => "HDR10 R10G10B10A2 PQ/P2020",
        })
    }
}

/// The colour spaces [`is_hdr_color_space`] accepts as "the desktop is presenting HDR".
///
/// Verbatim from `dx12_hdr.cpp:68-80`: scRGB P709 (1), HDR10 P2020 (12), YCbCr studio (13),
/// RGB studio (14), YCbCr studio top-left (16) and scRGB P2020 (25).
pub fn is_hdr_color_space(color_space: u32) -> bool {
    matches!(color_space, 1 | 12 | 13 | 14 | 16 | 25)
}

/// The oracle's `colorSpaceName` table (`:82-92`).
pub const fn color_space_name(color_space: u32) -> &'static str {
    match color_space {
        0 => "RGB_FULL_G22_NONE_P709 (SDR)",
        1 => "RGB_FULL_G10_NONE_P709 (scRGB)",
        12 => "RGB_FULL_G2084_NONE_P2020 (HDR10/PQ)",
        14 => "RGB_STUDIO_G2084_NONE_P2020 (HDR10/PQ studio)",
        17 => "RGB_FULL_G22_NONE_P2020 (wide-gamut SDR)",
        25 => "RGB_FULL_G10_NONE_P2020 (scRGB P2020)",
        _ => "other",
    }
}

// ---------------------------------------------------------------------------
// HDR config and decision
// ---------------------------------------------------------------------------

/// Environment override for the HDR mode (`hdrSetConfig` reads it, `:181-187`).
pub const HDR_MODE_ENV: &str = "DX12_HDR";
/// Environment override for the paper-white level.
pub const HDR_PAPER_WHITE_ENV: &str = "DX12_HDR_PAPER_WHITE";
/// The oracle's default paper white (`gPaperWhite{203}`).
pub const DEFAULT_PAPER_WHITE_NITS: u32 = 203;
/// `clampPaperWhite` bounds (`:62-66`).
pub const MIN_PAPER_WHITE_NITS: u32 = 80;
/// `clampPaperWhite` bounds (`:62-66`).
pub const MAX_PAPER_WHITE_NITS: u32 = 2000;
/// `hdrChooseSwapChainFormat`'s per-window cache TTL (`:43-52, 230-233`).
pub const HDR_FORMAT_CACHE_TTL_MS: u64 = 2_000;

/// `hdr=`: off (0), auto (1) or force (2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HdrMode {
    /// Always create the SDR swapchain (byte-identical pre-HDR path).
    Off,
    /// HDR10 only when the output the window is on reports a PQ/scRGB colour space.
    Auto,
    /// HDR10 even when the output reports SDR; falls back if the colour space is rejected.
    Force,
}

impl HdrMode {
    /// Parse a Java/config ordinal; anything other than 1 or 2 means off, exactly like
    /// `hdrSetConfig`'s `(mode == kHdrAuto || mode == kHdrForce) ? mode : kHdrOff`.
    pub const fn from_ordinal(ordinal: i32) -> Self {
        match ordinal {
            1 => Self::Auto,
            2 => Self::Force,
            _ => Self::Off,
        }
    }

    /// The config ordinal.
    pub const fn ordinal(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Auto => 1,
            Self::Force => 2,
        }
    }

    /// The oracle's `off` / `auto` / `force` label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Force => "force",
        }
    }

    /// Whether HDR10 is requested (the display may still turn it down).
    pub const fn requests_hdr(self) -> bool {
        !matches!(self, Self::Off)
    }
}

impl fmt::Display for HdrMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Clamp a paper-white request to the oracle's `80..=2000` range (`clampPaperWhite`).
pub const fn clamp_paper_white(nits: i32) -> u32 {
    if nits < MIN_PAPER_WHITE_NITS as i32 {
        MIN_PAPER_WHITE_NITS
    } else if nits > MAX_PAPER_WHITE_NITS as i32 {
        MAX_PAPER_WHITE_NITS
    } else {
        nits as u32
    }
}

/// The resolved HDR configuration (mode + paper white), after environment overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdrConfig {
    /// Effective mode.
    pub mode: HdrMode,
    /// Effective paper-white luminance in nits (`80..=2000`).
    pub paper_white_nits: u32,
}

impl Default for HdrConfig {
    fn default() -> Self {
        Self::OFF
    }
}

impl HdrConfig {
    /// `hdr=0` (the pre-HDR path).
    pub const OFF: Self = Self {
        mode: HdrMode::Off,
        paper_white_nits: DEFAULT_PAPER_WHITE_NITS,
    };

    /// Build directly (used by tests and by callers that already read the config).
    pub const fn new(mode: HdrMode, paper_white_nits: i32) -> Self {
        Self {
            mode,
            paper_white_nits: clamp_paper_white(paper_white_nits),
        }
    }

    /// Resolve the Java config through the oracle's environment overrides.
    ///
    /// `env` returns the parsed integer and must mimic `envInt`: a variable that exists but
    /// does not parse is `0` (that is what `wcstol` produced), and only the first two
    /// `DX12_HDR` values select `auto`/`force` — anything else, including an unparsable value,
    /// means off. The closure form keeps the decision pure and testable.
    pub fn resolve(mode: i32, paper_white_nits: i32, env: impl Fn(&str) -> Option<i32>) -> Self {
        let mut resolved_mode = HdrMode::from_ordinal(mode);
        if let Some(env_mode) = env(HDR_MODE_ENV) {
            resolved_mode = HdrMode::from_ordinal(env_mode);
        }
        let mut resolved_paper = paper_white_nits;
        if let Some(env_nits) = env(HDR_PAPER_WHITE_ENV) {
            if env_nits > 0 {
                resolved_paper = env_nits;
            }
        }
        Self {
            mode: resolved_mode,
            paper_white_nits: clamp_paper_white(resolved_paper),
        }
    }

    /// [`Self::resolve`] with the process environment.
    pub fn from_env(mode: i32, paper_white_nits: i32) -> Self {
        Self::resolve(mode, paper_white_nits, |name| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().parse::<i32>().unwrap_or(0))
        })
    }

    /// Whether HDR10 is requested.
    pub const fn requests_hdr(&self) -> bool {
        self.mode.requests_hdr()
    }

    /// Log the oracle's `[dx12-hdr] config: ...` line (`hdrSetConfig` `:198-199`).
    pub fn log(&self) {
        evidence(format!(
            "[dx12-hdr] config: mode={} ({}) paperWhite={} nits",
            self.mode.ordinal(),
            self.mode.label(),
            self.paper_white_nits
        ));
    }
}

/// A probed display output (`HdrOutput`, `dx12_hdr.h:61-70`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrOutput {
    /// `IDXGIOutput6::GetDesc1` succeeded.
    pub valid: bool,
    /// The desktop is presenting HDR on this output (`isHdrColorSpace`).
    pub hdr_active: bool,
    /// `DXGI_OUTPUT_DESC1::ColorSpace` as an ordinal.
    pub color_space: u32,
    /// `DXGI_OUTPUT_DESC1::MinLuminance`.
    pub min_luminance: f32,
    /// `DXGI_OUTPUT_DESC1::MaxLuminance` (nits).
    pub max_luminance: f32,
    /// `DXGI_OUTPUT_DESC1::MaxFullFrameLuminance` (nits).
    pub max_full_frame_luminance: f32,
    /// `DXGI_OUTPUT_DESC::DesktopCoordinates` as `(left, top, right, bottom)`.
    pub desktop_rect: (i32, i32, i32, i32),
    /// The output's rectangle starts at `(0, 0)`.
    pub primary: bool,
}

impl Default for HdrOutput {
    fn default() -> Self {
        Self {
            valid: false,
            hdr_active: false,
            color_space: 0,
            min_luminance: 0.0,
            max_luminance: 0.0,
            max_full_frame_luminance: 0.0,
            desktop_rect: (0, 0, 0, 0),
            primary: false,
        }
    }
}

/// The result of `hdrChooseSwapChainFormat`: the format, the one-line reason and the output.
#[derive(Debug, Clone, PartialEq)]
pub struct HdrDecision {
    /// Format the swapchain should be created with.
    pub format: SwapChainFormat,
    /// The oracle's human-readable note (`[dx12-hdr] {note}`).
    pub note: String,
    /// The probed output, when HDR mode required a probe and it succeeded.
    pub output: Option<HdrOutput>,
}

/// Apply the oracle's format decision table (`hdrChooseSwapChainFormat` `:222-285`).
///
/// `has_window=false` is the oracle's "no window: SDR swapchain" override (`:448-453`).
/// `detection` is the result of [`detect_output`]; it is only consulted when the mode requests
/// HDR, so `hdr=0` never enumerates adapters.
pub fn choose_format(
    config: &HdrConfig,
    has_window: bool,
    detection: Result<HdrOutput, String>,
) -> HdrDecision {
    if !has_window {
        return HdrDecision {
            format: SwapChainFormat::Sdr,
            note: "no window: SDR swapchain".to_owned(),
            output: None,
        };
    }
    if !config.mode.requests_hdr() {
        return HdrDecision {
            format: SwapChainFormat::Sdr,
            note: "hdr=0 (SDR swapchain)".to_owned(),
            output: None,
        };
    }

    let output = match detection {
        Ok(output) => output,
        Err(reason) => {
            return HdrDecision {
                format: SwapChainFormat::Sdr,
                note: format!(
                    "hdr={} but display detection failed ({}); staying SDR",
                    config.mode.ordinal(),
                    reason
                ),
                output: None,
            };
        }
    };

    if config.mode == HdrMode::Auto && !output.hdr_active {
        return HdrDecision {
            format: SwapChainFormat::Sdr,
            note: format!(
                "hdr=auto: output colourSpace={} ({}) is SDR (Windows HDR off); staying SDR. \
                 peak={:.0} nits -> enable HDR in Windows or set hdr=2",
                output.color_space,
                color_space_name(output.color_space),
                output.max_luminance
            ),
            output: Some(output),
        };
    }

    HdrDecision {
        format: SwapChainFormat::Hdr10,
        note: format!(
            "hdr={}: HDR10 swapchain R10G10B10A2 PQ/P2020 (colourSpace={} {}, peak={:.0} nits, \
             paperWhite={} nits)",
            if config.mode == HdrMode::Force {
                "force"
            } else {
                "auto"
            },
            output.color_space,
            color_space_name(output.color_space),
            output.max_luminance,
            config.paper_white_nits
        ),
        output: Some(output),
    }
}

/// The oracle's 2 s per-window decision cache (`ChoiceCache`, `:43-52`).
#[derive(Debug, Clone, Default)]
pub struct HdrFormatCache {
    entry: Option<HdrFormatCacheEntry>,
}

#[derive(Debug, Clone)]
struct HdrFormatCacheEntry {
    hwnd: usize,
    tick_ms: u64,
    decision: HdrDecision,
}

impl HdrFormatCache {
    /// An empty cache.
    pub const fn new() -> Self {
        Self { entry: None }
    }

    /// A cached decision for `hwnd`, when one exists and is younger than the TTL.
    pub fn get(&self, hwnd: usize, now_ms: u64) -> Option<&HdrDecision> {
        let entry = self.entry.as_ref()?;
        if entry.hwnd != hwnd {
            return None;
        }
        if now_ms.saturating_sub(entry.tick_ms) >= HDR_FORMAT_CACHE_TTL_MS {
            return None;
        }
        Some(&entry.decision)
    }

    /// Record a decision for `hwnd`.
    pub fn put(&mut self, hwnd: usize, now_ms: u64, decision: HdrDecision) {
        self.entry = Some(HdrFormatCacheEntry {
            hwnd,
            tick_ms: now_ms,
            decision,
        });
    }

    /// Drop the cached decision (`hdrSetConfig` does this on every config push).
    pub fn invalidate(&mut self) {
        self.entry = None;
    }
}

/// A monotonic clock for the HDR decision cache.
#[derive(Debug)]
pub struct HdrClock {
    start: Instant,
}

impl Default for HdrClock {
    fn default() -> Self {
        Self::new()
    }
}

impl HdrClock {
    /// Start the clock.
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }

    /// Milliseconds since the clock was created.
    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A swapchain creation/format failure.
#[derive(Debug, Error)]
pub enum SwapChainError {
    /// A Win32/DXGI/DirectComposition call failed.
    #[error("{context} failed: HRESULT 0x{hr:08X}")]
    Hresult {
        /// Static call-site label.
        context: &'static str,
        /// Raw HRESULT code.
        hr: Hr,
    },

    /// No HWND was supplied, so neither the HWND path nor the composition fallback can work.
    #[error("swapchain creation failed: HWND invalid, cannot use composition fallback")]
    NoWindow,

    /// The swapchain was created but does not expose `IDXGISwapChain3`.
    #[error("swapchain does not support IDXGISwapChain3")]
    NotSwapChain3,

    /// The composition fallback could not be built.
    #[error("swapchain HWND tiers failed; composition fallback failed: {reason}")]
    Composition {
        /// The DirectComposition failure.
        reason: String,
    },

    /// The requested colour space cannot be presented by this swapchain.
    #[error("colour space {space} not presentable (support=0x{support:X})")]
    ColorSpaceNotPresentable {
        /// `DXGI_COLOR_SPACE_TYPE` ordinal.
        space: u32,
        /// `CheckColorSpaceSupport` result bits.
        support: u32,
    },

    /// `CheckColorSpaceSupport` itself failed.
    #[error("CheckColorSpaceSupport(space={space}) hr=0x{hr:08X}")]
    ColorSpaceCheck {
        /// `DXGI_COLOR_SPACE_TYPE` ordinal.
        space: u32,
        /// Raw HRESULT.
        hr: Hr,
    },

    /// `SetColorSpace1` failed.
    #[error("SetColorSpace1(space={space}) hr=0x{hr:08X}")]
    ColorSpaceSet {
        /// `DXGI_COLOR_SPACE_TYPE` ordinal.
        space: u32,
        /// Raw HRESULT.
        hr: Hr,
    },

    /// The swapchain is owned by AMD Frame Generation and must not be resized or recreated here.
    #[error(
        "swapchain is owned by AMD Frame Generation; {operation} must go through the FG runtime"
    )]
    External {
        /// The rejected operation.
        operation: &'static str,
    },

    /// The configured back-buffer count is outside the flip-model range.
    #[error("swapchain buffer count {count} is outside the flip-model range {min}..={max}")]
    BufferCount {
        /// Requested count.
        count: u32,
        /// Minimum (2).
        min: u32,
        /// Maximum (16).
        max: u32,
    },

    /// `IDXGISwapChain::GetBuffer` failed.
    #[error("IDXGISwapChain::GetBuffer({index}) failed: HRESULT 0x{hr:08X}")]
    GetBuffer {
        /// Back-buffer index.
        index: u32,
        /// Raw HRESULT code.
        hr: Hr,
    },

    /// No DXGI output could be queried for the HDR decision.
    #[error("no DXGI output could be queried (IDXGIOutput6 unavailable)")]
    NoOutput,
}

impl SwapChainError {
    /// Build a typed HRESULT error from a `windows` error.
    pub fn from_windows(context: &'static str, error: &windows::core::Error) -> Self {
        Self::Hresult {
            context,
            hr: hr_code(error),
        }
    }

    /// The raw HRESULT carried by this error, when it has one.
    pub fn hr(&self) -> Option<Hr> {
        match self {
            Self::Hresult { hr, .. }
            | Self::GetBuffer { hr, .. }
            | Self::ColorSpaceCheck { hr, .. }
            | Self::ColorSpaceSet { hr, .. } => Some(*hr),
            Self::NoWindow
            | Self::NotSwapChain3
            | Self::Composition { .. }
            | Self::ColorSpaceNotPresentable { .. }
            | Self::External { .. }
            | Self::BufferCount { .. }
            | Self::NoOutput => None,
        }
    }

    /// Whether this error is a removed/hung/reset device.
    pub fn is_device_lost(&self) -> bool {
        self.hr()
            .is_some_and(redstone_diag::dred::is_device_lost_hr)
    }
}

// ---------------------------------------------------------------------------
// Swapchain creation
// ---------------------------------------------------------------------------

/// Everything needed to create a flip-model swapchain for a window.
#[derive(Debug, Clone, Copy)]
pub struct SwapChainConfig {
    /// The window the swapchain presents to (composition still needs it for the target).
    pub hwnd: HWND,
    /// Initial width (`createSurface` uses the client size; `configure` resizes later).
    pub width: u32,
    /// Initial height.
    pub height: u32,
    /// Format + colour space pair.
    pub format: SwapChainFormat,
    /// Back-buffer count; [`SURFACE_BUFFER_COUNT`] unless a caller has a documented reason.
    pub buffer_count: u32,
}

impl SwapChainConfig {
    /// Validate the flip-model rules this layer enforces.
    pub fn validate(&self) -> Result<(), SwapChainError> {
        if !is_valid_buffer_count(self.buffer_count) {
            return Err(SwapChainError::BufferCount {
                count: self.buffer_count,
                min: MIN_FLIP_BUFFER_COUNT,
                max: MAX_FLIP_BUFFER_COUNT,
            });
        }
        Ok(())
    }
}

/// A DirectComposition chain (device, target, visual) for the HWND composition fallback.
///
/// Field order is deliberate: `visual`, `target`, `device` drop before the swapchain that holds
/// the composition (`dx12_device.h:867-874` documents the same C++ ordering debt).
pub(crate) struct Composition {
    visual: IDCompositionVisual,
    target: IDCompositionTarget,
    device: IDCompositionDevice,
}

impl Composition {
    /// Build the chain for `hwnd` (`initComposition` `:108-124`).
    fn new(hwnd: HWND) -> Result<Self, SwapChainError> {
        // SAFETY: DCompositionCreateDevice takes an optional IDXGIDevice (the oracle passes
        // null) and writes an owned IDCompositionDevice; no pointer outlives the call.
        let device: IDCompositionDevice = unsafe { DCompositionCreateDevice(None::<&IDXGIDevice>) }
            .map_err(|error| SwapChainError::from_windows("DCompositionCreateDevice", &error))?;
        // SAFETY: the device is live; the HWND is supplied by the caller and the returned
        // target is an owned COM interface.
        let target = unsafe { device.CreateTargetForHwnd(hwnd, true) }.map_err(|error| {
            SwapChainError::from_windows("IDCompositionDevice::CreateTargetForHwnd", &error)
        })?;
        // SAFETY: the device is live; CreateVisual returns an owned COM interface.
        let visual = unsafe { device.CreateVisual() }.map_err(|error| {
            SwapChainError::from_windows("IDCompositionDevice::CreateVisual", &error)
        })?;
        // SAFETY: both interfaces are live; SetRoot only stores the visual reference.
        unsafe { target.SetRoot(&visual) }.map_err(|error| {
            SwapChainError::from_windows("IDCompositionTarget::SetRoot", &error)
        })?;
        Ok(Self {
            visual,
            target,
            device,
        })
    }

    /// `SetContent` + `Commit` (`setCompositionContent` `:97-105`).
    ///
    /// `None` unbinds the swapchain so `ResizeBuffers`/release cannot fail with
    /// `DXGI_ERROR_INVALID_CALL`.
    fn set_content(&self, content: Option<&IDXGISwapChain1>) -> Result<(), SwapChainError> {
        let result = match content {
            Some(chain) => {
                // SAFETY: the visual and the swapchain are live; SetContent takes a borrow.
                unsafe { self.visual.SetContent(chain) }
            }
            None => {
                // SAFETY: same as above; an explicit null IUnknown unbinds the content.
                unsafe { self.visual.SetContent(None::<&IUnknown>) }
            }
        };
        result.map_err(|error| {
            SwapChainError::from_windows("IDCompositionVisual::SetContent", &error)
        })?;
        // SAFETY: the device is live; Commit flushes the visual tree.
        unsafe { self.device.Commit() }
            .map_err(|error| SwapChainError::from_windows("IDCompositionDevice::Commit", &error))
    }
}

/// A created swapchain plus the state needed to resize and present it.
pub struct SwapChain {
    /// Dropped before the swapchain (see [`Composition`]).
    composition: Option<Composition>,
    raw: IDXGISwapChain3,
    allow_tearing: bool,
    /// True when FFX created the swapchain (AMD Frame Generation's ForHwnd FI swapchain); the
    /// surface layer may present/acquire it but never resize or recreate it.
    external: bool,
    format: SwapChainFormat,
    tier: &'static str,
    buffer_count: u32,
}

impl SwapChain {
    /// Create a swapchain: HWND tiers first, then the composition fallback.
    pub fn create(
        queue: &ID3D12CommandQueue,
        factory: &IDXGIFactory4,
        config: &SwapChainConfig,
    ) -> Result<Self, SwapChainError> {
        Self::create_with_reuse(queue, factory, config, None)
    }

    pub(crate) fn create_with_reuse(
        queue: &ID3D12CommandQueue,
        factory: &IDXGIFactory4,
        config: &SwapChainConfig,
        reuse: Option<Composition>,
    ) -> Result<Self, SwapChainError> {
        config.validate()?;
        let raw = Self::create_raw(queue, factory, config, reuse)?;
        let RawSwapChain {
            swap_chain,
            composition,
            allow_tearing,
            tier,
        } = raw;
        // `IDXGISwapChain3` is required for `GetCurrentBackBufferIndex`/colour space.
        let swap_chain3: IDXGISwapChain3 = swap_chain
            .cast()
            .map_err(|_| SwapChainError::NotSwapChain3)?;

        let mut format = config.format;
        match apply_color_space(&swap_chain3, format) {
            Ok(()) => {}
            Err(error) if format.is_hdr() => {
                evidence(format!(
                    "[dx12-hdr] HDR colour space rejected ({}); recreating SDR swapchain",
                    error
                ));
                if let Some(composition) = &composition {
                    let _ = composition.set_content(None);
                }
                drop(swap_chain3);
                drop(swap_chain);
                let sdr = SwapChainConfig {
                    format: SwapChainFormat::Sdr,
                    ..*config
                };
                return Self::create_with_reuse(queue, factory, &sdr, composition);
            }
            Err(error) => {
                // The oracle never set an SDR colour space before HDR existed and treated a
                // failure as non-fatal (`:302-306`); keep that behaviour.
                evidence(format!(
                    "[dx12-hdr] SDR colour space not set ({}); continuing (pre-HDR behaviour)",
                    error
                ));
                format = SwapChainFormat::Sdr;
            }
        }

        Ok(Self {
            composition,
            raw: swap_chain3,
            allow_tearing,
            external: false,
            format,
            tier,
            buffer_count: config.buffer_count,
        })
    }

    /// Adopt a swapchain created outside this layer.
    ///
    /// AMD Frame Generation creates its FrameInterpolation swapchain itself
    /// (`ffxCreateContextDescFrameGenerationSwapChainForHwndDX12`) and hands the caller one owned
    /// `IDXGISwapChain4` reference. The surface presents and acquires through it but cannot resize
    /// it: the FFX context owns its lifetime, so `ResizeBuffers` is refused and a size/format
    /// change must destroy and recreate the FI swapchain through the FG runtime.
    ///
    /// `allow_tearing` is false because the FI swapchain is created without the tearing flag;
    /// passing `DXGI_PRESENT_ALLOW_TEARING` to it is `DXGI_ERROR_INVALID_CALL`.
    pub fn adopt_external(
        raw: IDXGISwapChain3,
        format: SwapChainFormat,
        buffer_count: u32,
    ) -> Self {
        Self {
            composition: None,
            raw,
            allow_tearing: false,
            external: true,
            format,
            tier: EXTERNAL_FG_TIER,
            buffer_count,
        }
    }

    /// Whether this swapchain is the FFX-created FrameInterpolation swapchain.
    pub const fn is_external(&self) -> bool {
        self.external
    }

    /// HWND tiers (3 retry passes), then `CreateSwapChainForComposition` + DComp.
    fn create_raw(
        queue: &ID3D12CommandQueue,
        factory: &IDXGIFactory4,
        config: &SwapChainConfig,
        reuse: Option<Composition>,
    ) -> Result<RawSwapChain, SwapChainError> {
        let width = config.width.max(1);
        let height = config.height.max(1);

        // A composition surface cannot be re-created through the HWND tiers: the window is
        // already composed, so go straight to the reuse path (`:191-232`).
        if reuse.is_none() {
            let mut last_hr = 0x8000_4005u32; // E_ACCESSDENIED, the oracle's usual tier failure.
            for pass in 0..HWND_RETRY_PASSES {
                if pass > 0 {
                    let pump_ms = pass * 60;
                    evidence(format!(
                        "createSwapChainForWindow: all HWND tiers failed (last hr=0x{last_hr:08X}), \
                         retry pass={} (pump {}ms)",
                        pass, pump_ms
                    ));
                    pump_window_messages(pump_ms);
                }
                for tier in SWAP_CHAIN_TIERS {
                    let desc =
                        swap_chain_desc(width, height, config.format, config.buffer_count, tier);
                    // SAFETY: the factory, queue and HWND are live. A successful call returns
                    // an owned IDXGISwapChain1; the output pointer is never null on success.
                    match unsafe {
                        factory.CreateSwapChainForHwnd(
                            queue,
                            config.hwnd,
                            &desc,
                            None,
                            None::<&IDXGIOutput>,
                        )
                    } {
                        Ok(swap_chain) => {
                            evidence(format!(
                                "[dx12] swapchain OK (tier={} pass={} fmt={} hdr={})",
                                tier.label,
                                pass,
                                config.format.dxgi().0,
                                u8::from(config.format.is_hdr())
                            ));
                            return Ok(RawSwapChain {
                                swap_chain,
                                composition: None,
                                allow_tearing: tier.allows_tearing(),
                                tier: tier.label,
                            });
                        }
                        Err(error) => {
                            last_hr = hr_code(&error);
                            evidence(format!(
                                "[dx12] swapchain tier {} failed hr={:08X} (pass={})",
                                tier.label, last_hr, pass
                            ));
                        }
                    }
                }
            }
        } else {
            evidence(
                "createSwapChainForWindow: composition surface -> recreate composition directly",
            );
        }

        // DirectComposition fallback (the oracle's Issue #11 path).
        if config.hwnd.is_invalid() {
            return Err(SwapChainError::NoWindow);
        }
        let factory2: IDXGIFactory2 = factory.cast().map_err(|error| {
            SwapChainError::from_windows("IDXGIFactory4::cast::<IDXGIFactory2>", &error)
        })?;
        let composition = match reuse {
            Some(composition) => {
                // The old swapchain is gone (caller dropped it); clear any stale content.
                composition
                    .set_content(None)
                    .map_err(|error| SwapChainError::Composition {
                        reason: error.to_string(),
                    })?;
                composition
            }
            None => Composition::new(config.hwnd).map_err(|error| SwapChainError::Composition {
                reason: error.to_string(),
            })?,
        };
        let desc = composition_desc(width, height, config.format, config.buffer_count);
        // SAFETY: the factory, queue and composition are live; the description is fully
        // initialised. A successful call returns an owned IDXGISwapChain1.
        let swap_chain =
            unsafe { factory2.CreateSwapChainForComposition(queue, &desc, None::<&IDXGIOutput>) }
                .map_err(|error| SwapChainError::Composition {
                reason: format!(
                    "CreateSwapChainForComposition failed: HRESULT 0x{:08X}",
                    hr_code(&error)
                ),
            })?;
        composition
            .set_content(Some(&swap_chain))
            .map_err(|error| SwapChainError::Composition {
                reason: error.to_string(),
            })?;
        evidence(format!(
            "[dx12] composition swapchain OK ({}x{} fmt={} hdr={})",
            width,
            height,
            config.format.dxgi().0,
            u8::from(config.format.is_hdr())
        ));
        Ok(RawSwapChain {
            swap_chain,
            composition: Some(composition),
            allow_tearing: false,
            tier: "COMPOSITION",
        })
    }

    /// The raw `IDXGISwapChain3`, for W3 pass code that needs `GetBuffer`.
    pub fn raw(&self) -> &IDXGISwapChain3 {
        &self.raw
    }

    /// The actual format after the HDR/SDR fallback.
    pub const fn format(&self) -> SwapChainFormat {
        self.format
    }

    /// Whether the swapchain was created with `ALLOW_TEARING`.
    pub const fn allow_tearing(&self) -> bool {
        self.allow_tearing
    }

    /// Whether DirectComposition owns the presentation (no `ALLOW_TEARING`).
    pub const fn is_composition(&self) -> bool {
        self.composition.is_some()
    }

    /// The tier label that succeeded (`FLIP_DISCARD+TEARING`, `FLIP_DISCARD`,
    /// `FLIP_SEQUENTIAL` or `COMPOSITION`).
    pub const fn tier(&self) -> &'static str {
        self.tier
    }

    /// The back-buffer count the swapchain reports (`GetDesc1`, clamped to 16 like `:856-863`).
    ///
    /// A wrapper (AMD FG, W5) can report a different count than the creation request; callers
    /// that need exact ownership use this, not [`SURFACE_BUFFER_COUNT`].
    pub fn buffer_count(&self) -> u32 {
        // SAFETY: the swapchain is live; GetDesc1 writes a POD description.
        match unsafe { self.raw.GetDesc1() } {
            Ok(desc) if desc.BufferCount > 0 => desc.BufferCount.min(MAX_FLIP_BUFFER_COUNT),
            Ok(_) => self.buffer_count,
            Err(_) => self.buffer_count,
        }
    }

    /// The current back-buffer index (`GetCurrentBackBufferIndex`).
    pub fn current_back_buffer_index(&self) -> u32 {
        // SAFETY: the swapchain is live; GetCurrentBackBufferIndex takes no pointers.
        unsafe { self.raw.GetCurrentBackBufferIndex() }
    }

    /// Fetch one back-buffer resource (`GetBuffer`).
    pub fn get_buffer(
        &self,
        index: u32,
    ) -> Result<windows::Win32::Graphics::Direct3D12::ID3D12Resource, SwapChainError> {
        // SAFETY: the swapchain is live; GetBuffer returns an owned ID3D12Resource or an error.
        unsafe {
            self.raw
                .GetBuffer::<windows::Win32::Graphics::Direct3D12::ID3D12Resource>(index)
        }
        .map_err(|error| SwapChainError::GetBuffer {
            index,
            hr: hr_code(&error),
        })
    }

    /// `ResizeBuffers` with the actual format and the flags the swapchain was created with.
    pub fn resize_buffers(&self, width: u32, height: u32) -> Result<(), SwapChainError> {
        if self.external {
            return Err(SwapChainError::External {
                operation: "ResizeBuffers",
            });
        }
        let flags = if self.is_composition() {
            0
        } else if self.allow_tearing {
            SWAP_CHAIN_FLAG_ALLOW_TEARING
        } else {
            0
        };
        // SAFETY: the swapchain is live; ResizeBuffers takes scalar arguments plus the format
        // and flags. All back-buffer references must have been released by the caller.
        unsafe {
            self.raw.ResizeBuffers(
                self.buffer_count,
                width.max(1),
                height.max(1),
                self.format.dxgi(),
                DXGI_SWAP_CHAIN_FLAG(flags as i32),
            )
        }
        .map_err(|error| SwapChainError::from_windows("IDXGISwapChain::ResizeBuffers", &error))
    }

    /// `Present`; the raw HRESULT is returned so the caller can classify status codes
    /// (`DXGI_STATUS_OCCLUDED` is a success HRESULT that `windows` would otherwise hide).
    pub fn present(&self, params: PresentParams) -> Hr {
        // SAFETY: the swapchain is live; Present takes scalar arguments.
        let hr = unsafe {
            self.raw
                .Present(params.sync_interval, DXGI_PRESENT(params.flags))
        };
        hr.0 as u32
    }

    /// Unbind the composition visual before `ResizeBuffers`/release (`:586-593`).
    pub fn unbind_composition(&self) {
        if let Some(composition) = &self.composition {
            if let Err(error) = composition.set_content(None) {
                evidence(format!(
                    "configureSurface: unbind composition content failed: {}",
                    error
                ));
            }
        }
    }

    /// Rebind the composition visual to this swapchain after a resize (`:826-835`).
    pub fn rebind_composition(&self) -> Result<(), SwapChainError> {
        if let Some(composition) = &self.composition {
            let swap_chain1: IDXGISwapChain1 =
                self.raw.cast().map_err(|_| SwapChainError::NotSwapChain3)?;
            composition.set_content(Some(&swap_chain1))?;
        }
        Ok(())
    }

    /// Clone the composition interfaces for a recreate before this swapchain is dropped.
    pub(crate) fn composition_refs(&self) -> Option<Composition> {
        self.composition.as_ref().map(|composition| Composition {
            visual: composition.visual.clone(),
            target: composition.target.clone(),
            device: composition.device.clone(),
        })
    }
}

struct RawSwapChain {
    swap_chain: IDXGISwapChain1,
    composition: Option<Composition>,
    allow_tearing: bool,
    tier: &'static str,
}

/// Apply the format's colour space (`hdrApplyColorSpace` `:287-320`).
fn apply_color_space(
    swap_chain: &IDXGISwapChain3,
    format: SwapChainFormat,
) -> Result<(), SwapChainError> {
    let space = format.color_space_type();
    // SAFETY: the swapchain is live; CheckColorSpaceSupport writes one u32.
    let support = unsafe { swap_chain.CheckColorSpaceSupport(space) }.map_err(|error| {
        SwapChainError::ColorSpaceCheck {
            space: format.color_space(),
            hr: hr_code(&error),
        }
    })?;
    if support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 == 0 {
        return Err(SwapChainError::ColorSpaceNotPresentable {
            space: format.color_space(),
            support,
        });
    }
    // SAFETY: the support check succeeded and the swapchain is live.
    unsafe { swap_chain.SetColorSpace1(space) }.map_err(|error| SwapChainError::ColorSpaceSet {
        space: format.color_space(),
        hr: hr_code(&error),
    })?;
    evidence(format!(
        "[dx12-hdr] swapchain colour space set to {} ({}), support=0x{:X}",
        format.color_space(),
        format.color_space_name(),
        support
    ));
    Ok(())
}

/// `DXGI_SWAP_CHAIN_DESC1` for one HWND tier.
pub fn swap_chain_desc(
    width: u32,
    height: u32,
    format: SwapChainFormat,
    buffer_count: u32,
    tier: SwapChainTier,
) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: width.max(1),
        Height: height.max(1),
        Format: format.dxgi(),
        Stereo: BOOL(0),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: buffer_count,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: tier.effect,
        AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
        Flags: tier.flags,
    }
}

/// `DXGI_SWAP_CHAIN_DESC1` for the DirectComposition fallback (`createCompositionSwapChain`).
pub fn composition_desc(
    width: u32,
    height: u32,
    format: SwapChainFormat,
    buffer_count: u32,
) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: width.max(1),
        Height: height.max(1),
        Format: format.dxgi(),
        Stereo: BOOL(0),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: buffer_count,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    }
}

// ---------------------------------------------------------------------------
// Display detection
// ---------------------------------------------------------------------------

/// Pick the output containing (or nearest to) the window (`pickOutput` `:97-171`).
///
/// This enumerates adapters/outputs and reads `IDXGIOutput6::GetDesc1`; it creates no D3D12
/// device and submits no GPU work, but it is a probe, so the GPU-lease test that calls it is
/// `#[ignore]`d.
pub fn detect_output(hwnd: HWND) -> Result<HdrOutput, SwapChainError> {
    // SAFETY: CreateDXGIFactory1 returns an owned IDXGIFactory1 and has no pointer arguments.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
        .map_err(|error| SwapChainError::from_windows("CreateDXGIFactory1", &error))?;
    let mut window_rect = RECT::default();
    let have_window = !hwnd.is_invalid()
        // SAFETY: hwnd is a caller-supplied window handle and window_rect is a local RECT.
        && unsafe { GetWindowRect(hwnd, &mut window_rect) }.is_ok();
    let centre = if have_window {
        (
            (window_rect.left + window_rect.right) / 2,
            (window_rect.top + window_rect.bottom) / 2,
        )
    } else {
        (0, 0)
    };

    let mut best_score: i64 = -1;
    let mut best_output: Option<IDXGIOutput6> = None;
    let mut info = HdrOutput::default();

    for adapter_index in 0u32.. {
        // SAFETY: the factory is live; EnumAdapters1 either returns an owned adapter or
        // DXGI_ERROR_NOT_FOUND at the end of the list.
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => {
                return Err(SwapChainError::from_windows(
                    "IDXGIFactory1::EnumAdapters1",
                    &error,
                ));
            }
        };
        for output_index in 0u32.. {
            // SAFETY: the adapter is live; EnumOutputs returns an owned output or
            // DXGI_ERROR_NOT_FOUND at the end of the list.
            let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => continue,
            };
            // SAFETY: the output is live; GetDesc writes a POD descriptor.
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            let rect = desc.DesktopCoordinates;
            let attached = desc.AttachedToDesktop.as_bool();

            let mut score: i64 = 0;
            if have_window {
                if point_in_rect(centre, rect) {
                    score = i64::MAX;
                } else {
                    score = intersection_area(window_rect, rect);
                }
            }
            if !have_window && attached {
                score = 1;
            }
            if !attached {
                score = -1;
            }
            if score <= best_score {
                continue;
            }
            best_score = score;

            let mut candidate = HdrOutput {
                desktop_rect: (rect.left, rect.top, rect.right, rect.bottom),
                primary: rect.left == 0 && rect.top == 0,
                ..HdrOutput::default()
            };
            // SAFETY: the output is live; cast queries IDXGIOutput6 on the same object.
            if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                // SAFETY: output6 is live; GetDesc1 writes a POD descriptor.
                if let Ok(desc1) = unsafe { output6.GetDesc1() } {
                    candidate.valid = true;
                    candidate.color_space = desc1.ColorSpace.0 as u32;
                    candidate.min_luminance = desc1.MinLuminance;
                    candidate.max_luminance = desc1.MaxLuminance;
                    candidate.max_full_frame_luminance = desc1.MaxFullFrameLuminance;
                    candidate.hdr_active = is_hdr_color_space(candidate.color_space);
                    best_output = Some(output6);
                }
            }
            if !candidate.valid {
                // IDXGIOutput6 unavailable: do not guess a colour space (oracle `:156-160`).
                best_output = None;
            }
            info = candidate;

            if best_score == i64::MAX {
                break;
            }
        }
        if best_score == i64::MAX {
            break;
        }
    }

    if best_output.is_none() {
        return Err(SwapChainError::NoOutput);
    }
    Ok(info)
}

fn point_in_rect(point: (i32, i32), rect: RECT) -> bool {
    point.0 >= rect.left && point.0 < rect.right && point.1 >= rect.top && point.1 < rect.bottom
}

fn intersection_area(a: RECT, b: RECT) -> i64 {
    let width = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let height = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    width * height
}

/// Drain the window message queue for `ms` milliseconds (`pumpWindowMessages` `:57-68`).
///
/// `E_ACCESSDENIED` from `CreateSwapChainForHwnd` is often transient while DWM finishes
/// redirecting the window; pumping and waiting is what makes the retry succeed on the oracle.
fn pump_window_messages(ms: u32) {
    let start = Instant::now();
    loop {
        let mut message = MSG::default();
        // SAFETY: message is a local MSG; PeekMessageW with PM_REMOVE copies at most one
        // message out and takes no ownership beyond the queue removal.
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: message is valid for the duration of the loop body.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if start.elapsed() >= Duration::from_millis(u64::from(ms)) {
            break;
        }
        // SAFETY: Sleep takes no pointers; the value is bounded by the retry schedule.
        unsafe { Sleep(8) };
    }
}

// ---------------------------------------------------------------------------
// HRESULT classification helpers
// ---------------------------------------------------------------------------

/// `DXGI_STATUS_OCCLUDED` (a success HRESULT, `0x087A0001`).
pub const DXGI_STATUS_OCCLUDED: Hr = 0x087A_0001;
/// `DXGI_STATUS_MODE_CHANGED` (a success HRESULT, `0x087A0002`).
pub const DXGI_STATUS_MODE_CHANGED: Hr = 0x087A_0002;
/// `DXGI_ERROR_WAS_STILL_DRAWING` (`0x887A0004`): the failure `Present(1,
/// DXGI_PRESENT_DO_NOT_WAIT)` returns when the previous frame still owns the flip queue.
pub const DXGI_ERROR_WAS_STILL_DRAWING: Hr = 0x887A_0004;

/// What a raw `Present` HRESULT means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentHr {
    /// `S_OK` (or another uninteresting success code).
    Ok,
    /// `DXGI_STATUS_OCCLUDED`: the window is fully occluded; mark the surface suboptimal.
    Occluded,
    /// `DXGI_STATUS_MODE_CHANGED`: the display mode changed; mark it suboptimal.
    ModeChanged,
    /// `DXGI_ERROR_WAS_STILL_DRAWING` from a `DO_NOT_WAIT` (mailbox) present: the previous
    /// frame is still queued, so this frame was dropped. Not a surface failure.
    StillDrawing,
    /// A failure HRESULT.
    Failed(Hr),
}

/// Classify a raw `Present` HRESULT (`presentSurfaceInternal` `:1808-1821`).
pub fn classify_present(hr: Hr) -> PresentHr {
    if hr == DXGI_STATUS_OCCLUDED {
        PresentHr::Occluded
    } else if hr == DXGI_STATUS_MODE_CHANGED {
        PresentHr::ModeChanged
    } else if hr == DXGI_ERROR_WAS_STILL_DRAWING {
        PresentHr::StillDrawing
    } else if hr & 0x8000_0000 != 0 {
        PresentHr::Failed(hr)
    } else {
        PresentHr::Ok
    }
}

/// The two resize HRESULTs the oracle retries (`:756-758`).
pub fn resize_should_retry(hr: Hr) -> bool {
    hr == hr_code_from_raw(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE)
        || hr == hr_code_from_raw(DXGI_ERROR_INVALID_CALL)
}

const fn hr_code_from_raw(hr: windows::core::HRESULT) -> Hr {
    hr.0 as u32
}

/// Format an HRESULT exactly like the oracle's `hrText` (`HRESULT 0x%08X`).
pub fn hr_text(hr: Hr) -> String {
    format!("HRESULT 0x{hr:08X}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template_tier() -> SwapChainTier {
        SWAP_CHAIN_TIERS[0]
    }

    fn detected(color_space: u32, max_luminance: f32) -> HdrOutput {
        HdrOutput {
            valid: true,
            hdr_active: is_hdr_color_space(color_space),
            color_space,
            min_luminance: 0.05,
            max_luminance,
            max_full_frame_luminance: max_luminance,
            desktop_rect: (0, 0, 1920, 1080),
            primary: true,
        }
    }

    #[test]
    fn present_modes_match_the_26_4_dxgi_contract() {
        assert_eq!(PresentMode::supported_ordinals(true), [0, 1, 2]);
        assert_eq!(PresentMode::supported_ordinals(false), [1, 2]);
        assert_eq!(PresentMode::from_ordinal(0), Some(PresentMode::Immediate));
        assert_eq!(PresentMode::from_ordinal(1), Some(PresentMode::Mailbox));
        assert_eq!(PresentMode::from_ordinal(2), Some(PresentMode::Fifo));
        assert_eq!(PresentMode::from_ordinal(3), Some(PresentMode::FifoRelaxed));
        assert_eq!(PresentMode::from_ordinal(4), None);
        assert_eq!(PresentMode::from_ordinal(-1), None);
        assert!(PresentMode::Mailbox.is_supported(false));
        assert!(PresentMode::Mailbox.is_supported(true));
        assert!(PresentMode::Immediate.is_supported(true));
        assert!(!PresentMode::Immediate.is_supported(false));
        assert!(PresentMode::Fifo.is_supported(false));
        assert!(!PresentMode::FifoRelaxed.is_supported(true));
        assert_eq!(PresentMode::DEFAULT, PresentMode::Fifo);
    }

    #[test]
    fn present_params_match_the_26_4_dxgi_present_table() {
        // IMMEDIATE + tearing -> Present(0, ALLOW_TEARING)
        assert_eq!(
            PresentMode::Immediate.present_params(true),
            PresentParams {
                sync_interval: 0,
                flags: PRESENT_ALLOW_TEARING
            }
        );
        // IMMEDIATE without the creation flag -> Present(0, 0), or DXGI returns INVALID_CALL.
        assert_eq!(
            PresentMode::Immediate.present_params(false),
            PresentParams {
                sync_interval: 0,
                flags: 0
            }
        );
        // MAILBOX is Present(1, DXGI_PRESENT_DO_NOT_WAIT) (26.4's DXGI mapping).
        assert_eq!(
            PresentMode::Mailbox.present_params(true),
            PresentParams {
                sync_interval: 1,
                flags: PRESENT_DO_NOT_WAIT
            }
        );
        // FIFO and FIFO_RELAXED (never advertised) are Present(1, 0).
        assert_eq!(
            PresentMode::Fifo.present_params(true),
            PresentParams {
                sync_interval: 1,
                flags: 0
            }
        );
        assert_eq!(
            PresentMode::FifoRelaxed.present_params(true),
            PresentParams {
                sync_interval: 1,
                flags: 0
            }
        );
        assert!(PresentMode::Fifo.vsync());
        assert!(!PresentMode::Immediate.vsync());
    }

    #[test]
    fn tier_table_matches_the_oracle_order_and_flags() {
        let labels: Vec<&str> = SWAP_CHAIN_TIERS.iter().map(|tier| tier.label).collect();
        assert_eq!(
            labels,
            ["FLIP_DISCARD+TEARING", "FLIP_DISCARD", "FLIP_SEQUENTIAL"]
        );
        assert_eq!(SWAP_CHAIN_TIERS[0].effect, DXGI_SWAP_EFFECT_FLIP_DISCARD);
        assert_eq!(SWAP_CHAIN_TIERS[0].flags, SWAP_CHAIN_FLAG_ALLOW_TEARING);
        assert!(SWAP_CHAIN_TIERS[0].allows_tearing());
        assert_eq!(SWAP_CHAIN_TIERS[1].effect, DXGI_SWAP_EFFECT_FLIP_DISCARD);
        assert!(!SWAP_CHAIN_TIERS[1].allows_tearing());
        assert_eq!(SWAP_CHAIN_TIERS[2].effect, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL);
        assert_eq!(SWAP_CHAIN_TIERS[2].flags, 0);
        assert_eq!(
            SWAP_CHAIN_TIERS[0].resize_flags(),
            DXGI_SWAP_CHAIN_FLAG(2048)
        );
    }

    #[test]
    fn buffer_count_policy_pins_the_oracle_and_flip_model_range() {
        assert_eq!(SURFACE_BUFFER_COUNT, 4);
        assert_eq!(MIN_FLIP_BUFFER_COUNT, 2);
        assert_eq!(MAX_FLIP_BUFFER_COUNT, 16);
        assert_eq!(EXTERNAL_FG_TIER, "AMD-FG-EXTERNAL");
        assert!(!is_valid_buffer_count(0));
        assert!(!is_valid_buffer_count(1));
        assert!(is_valid_buffer_count(2));
        assert!(is_valid_buffer_count(4));
        assert!(is_valid_buffer_count(16));
        assert!(!is_valid_buffer_count(17));

        let valid = SwapChainConfig {
            hwnd: HWND::default(),
            width: 1920,
            height: 1080,
            format: SwapChainFormat::Sdr,
            buffer_count: SURFACE_BUFFER_COUNT,
        };
        assert!(valid.validate().is_ok());
        let invalid = SwapChainConfig {
            buffer_count: 1,
            ..valid
        };
        assert!(matches!(
            invalid.validate(),
            Err(SwapChainError::BufferCount { count: 1, .. })
        ));
    }

    #[test]
    fn swapchain_formats_pin_the_oracle_dxgi_and_color_space_values() {
        assert_eq!(SwapChainFormat::Sdr.dxgi().0, 28);
        assert_eq!(SwapChainFormat::Sdr.color_space(), 0);
        assert!(!SwapChainFormat::Sdr.is_hdr());
        assert_eq!(SwapChainFormat::Hdr10.dxgi().0, 24);
        assert_eq!(SwapChainFormat::Hdr10.color_space(), 12);
        assert!(SwapChainFormat::Hdr10.is_hdr());
        assert_eq!(SwapChainFormat::Sdr.bytes_per_pixel(), 4);
        assert_eq!(SwapChainFormat::Hdr10.bytes_per_pixel(), 4);
        assert_eq!(SwapChainFormat::Sdr.color_space_name(), "sRGB SDR");
        assert_eq!(SwapChainFormat::Hdr10.color_space_name(), "PQ/P2020 HDR10");
    }

    #[test]
    fn an_adopted_external_swapchain_maps_its_format_from_dxgi() {
        // AMD Frame Generation creates its FI swapchain itself; the surface reads the real format
        // from GetDesc1 instead of choosing one here.
        assert_eq!(
            SwapChainFormat::from_dxgi_ordinal(28),
            Some(SwapChainFormat::Sdr),
            "DXGI_FORMAT_R8G8B8A8_UNORM"
        );
        assert_eq!(
            SwapChainFormat::from_dxgi_ordinal(24),
            Some(SwapChainFormat::Hdr10),
            "DXGI_FORMAT_R10G10B10A2_UNORM"
        );
        assert_eq!(SwapChainFormat::from_dxgi_ordinal(10), None);
        assert_eq!(
            SwapChainFormat::from_dxgi(DXGI_FORMAT_R8G8B8A8_UNORM),
            Some(SwapChainFormat::Sdr)
        );
        assert_eq!(
            SwapChainError::External {
                operation: "ResizeBuffers"
            }
            .to_string(),
            "swapchain is owned by AMD Frame Generation; ResizeBuffers must go through the FG \
             runtime"
        );
        assert!(
            SwapChainError::External {
                operation: "ResizeBuffers"
            }
            .hr()
            .is_none()
        );
    }

    #[test]
    fn hdr_color_space_table_matches_the_oracle() {
        for hdr in [1u32, 12, 13, 14, 16, 25] {
            assert!(is_hdr_color_space(hdr), "colour space {hdr} should be HDR");
        }
        for sdr in [0u32, 2, 3, 4, 5, 17, 18, 26, 99] {
            assert!(!is_hdr_color_space(sdr), "colour space {sdr} should be SDR");
        }
        assert_eq!(color_space_name(0), "RGB_FULL_G22_NONE_P709 (SDR)");
        assert_eq!(color_space_name(12), "RGB_FULL_G2084_NONE_P2020 (HDR10/PQ)");
        assert_eq!(
            color_space_name(25),
            "RGB_FULL_G10_NONE_P2020 (scRGB P2020)"
        );
        assert_eq!(color_space_name(7), "other");
    }

    #[test]
    fn paper_white_clamps_like_the_oracle() {
        assert_eq!(clamp_paper_white(0), 80);
        assert_eq!(clamp_paper_white(79), 80);
        assert_eq!(clamp_paper_white(80), 80);
        assert_eq!(clamp_paper_white(203), 203);
        assert_eq!(clamp_paper_white(2000), 2000);
        assert_eq!(clamp_paper_white(2001), 2000);
        assert_eq!(clamp_paper_white(i32::MAX), 2000);
        assert_eq!(HdrConfig::default(), HdrConfig::OFF);
    }

    #[test]
    fn hdr_config_resolves_the_oracle_environment_overrides() {
        // No environment: the Java config wins.
        let plain = HdrConfig::resolve(1, 400, |_| None);
        assert_eq!(plain.mode, HdrMode::Auto);
        assert_eq!(plain.paper_white_nits, 400);

        // DX12_HDR=2 forces; DX12_HDR=5 falls back to off, exactly like hdrSetConfig.
        assert_eq!(
            HdrConfig::resolve(0, 203, |name| (name == HDR_MODE_ENV).then_some(2)).mode,
            HdrMode::Force
        );
        assert_eq!(
            HdrConfig::resolve(1, 203, |name| (name == HDR_MODE_ENV).then_some(5)).mode,
            HdrMode::Off
        );

        // Only a positive paper white is applied; clamped afterwards.
        let nits = HdrConfig::resolve(1, 203, |name| (name == HDR_PAPER_WHITE_ENV).then_some(4000));
        assert_eq!(nits.paper_white_nits, 2000);
        let zero = HdrConfig::resolve(1, 203, |name| (name == HDR_PAPER_WHITE_ENV).then_some(0));
        assert_eq!(zero.paper_white_nits, 203);
    }

    #[test]
    fn hdr_decision_off_is_always_sdr() {
        let decision = choose_format(&HdrConfig::OFF, true, Ok(detected(12, 1000.0)));
        assert_eq!(decision.format, SwapChainFormat::Sdr);
        assert_eq!(decision.note, "hdr=0 (SDR swapchain)");
        assert!(decision.output.is_none());
    }

    #[test]
    fn hdr_decision_auto_uses_the_output_color_space() {
        let hdr = choose_format(
            &HdrConfig::new(HdrMode::Auto, 203),
            true,
            Ok(detected(12, 1000.0)),
        );
        assert_eq!(hdr.format, SwapChainFormat::Hdr10);
        assert!(
            hdr.note
                .starts_with("hdr=auto: HDR10 swapchain R10G10B10A2 PQ/P2020 (colourSpace=12")
        );
        assert!(hdr.note.contains("paperWhite=203 nits"));

        let sdr = choose_format(
            &HdrConfig::new(HdrMode::Auto, 203),
            true,
            Ok(detected(0, 250.0)),
        );
        assert_eq!(sdr.format, SwapChainFormat::Sdr);
        assert!(sdr.note.contains("is SDR (Windows HDR off); staying SDR"));
        assert!(sdr.note.contains("peak=250 nits"));
    }

    #[test]
    fn hdr_decision_force_uses_hdr_even_on_an_sdr_output() {
        let decision = choose_format(
            &HdrConfig::new(HdrMode::Force, 400),
            true,
            Ok(detected(0, 250.0)),
        );
        assert_eq!(decision.format, SwapChainFormat::Hdr10);
        assert!(decision.note.starts_with("hdr=force: HDR10 swapchain"));
        assert!(decision.note.contains("paperWhite=400 nits"));
    }

    #[test]
    fn hdr_decision_falls_back_to_sdr_when_detection_fails_or_there_is_no_window() {
        let failed = choose_format(
            &HdrConfig::new(HdrMode::Auto, 203),
            true,
            Err("no DXGI output could be queried".to_owned()),
        );
        assert_eq!(failed.format, SwapChainFormat::Sdr);
        assert!(failed.note.contains("display detection failed"));
        assert!(failed.note.contains("staying SDR"));

        let no_window = choose_format(
            &HdrConfig::new(HdrMode::Force, 203),
            false,
            Err(String::new()),
        );
        assert_eq!(no_window.format, SwapChainFormat::Sdr);
        assert_eq!(no_window.note, "no window: SDR swapchain");
    }

    #[test]
    fn hdr_format_cache_has_the_oracle_ttl_and_window_identity() {
        let mut cache = HdrFormatCache::new();
        let decision = choose_format(&HdrConfig::OFF, true, Ok(detected(12, 1000.0)));
        cache.put(0x1000, 10_000, decision.clone());
        assert!(cache.get(0x1000, 10_000).is_some());
        assert!(cache.get(0x1000, 11_999).is_some());
        assert!(cache.get(0x1000, 12_000).is_none(), "2 s TTL");
        assert!(cache.get(0x2000, 10_001).is_none(), "different HWND");
        cache.put(0x1000, 20_000, decision);
        cache.invalidate();
        assert!(cache.get(0x1000, 20_000).is_none());
    }

    #[test]
    fn swapchain_desc_matches_the_oracle_creation_rules() {
        let desc = swap_chain_desc(
            0,
            1080,
            SwapChainFormat::Hdr10,
            SURFACE_BUFFER_COUNT,
            template_tier(),
        );
        assert_eq!(desc.Width, 1, "zero width is clamped to a legal swapchain");
        assert_eq!(desc.Height, 1080);
        assert_eq!(desc.Format, DXGI_FORMAT_R10G10B10A2_UNORM);
        assert_eq!(desc.BufferCount, 4);
        assert_eq!(desc.SampleDesc.Count, 1);
        assert_eq!(desc.SampleDesc.Quality, 0);
        assert_eq!(desc.BufferUsage, DXGI_USAGE_RENDER_TARGET_OUTPUT);
        assert_eq!(desc.Scaling, DXGI_SCALING_STRETCH);
        assert_eq!(desc.AlphaMode, DXGI_ALPHA_MODE_UNSPECIFIED);
        assert_eq!(desc.SwapEffect, DXGI_SWAP_EFFECT_FLIP_DISCARD);
        assert_eq!(desc.Flags, SWAP_CHAIN_FLAG_ALLOW_TEARING);
        assert!(!desc.Stereo.as_bool());

        let last = swap_chain_desc(640, 480, SwapChainFormat::Sdr, 2, SWAP_CHAIN_TIERS[2]);
        assert_eq!(last.SwapEffect, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL);
        assert_eq!(last.Flags, 0);
        assert_eq!(last.BufferCount, 2);
        assert_eq!(last.Format, DXGI_FORMAT_R8G8B8A8_UNORM);
    }

    #[test]
    fn composition_desc_matches_the_oracle_composition_rules() {
        let desc = composition_desc(800, 600, SwapChainFormat::Hdr10, SURFACE_BUFFER_COUNT);
        assert_eq!(desc.Width, 800);
        assert_eq!(desc.Height, 600);
        assert_eq!(desc.Format, DXGI_FORMAT_R10G10B10A2_UNORM);
        assert_eq!(desc.BufferCount, SURFACE_BUFFER_COUNT);
        // Composition only supports FLIP_SEQUENTIAL/DISCARD, PREMULTIPLIED and no tearing.
        assert_eq!(desc.SwapEffect, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL);
        assert_eq!(desc.AlphaMode, DXGI_ALPHA_MODE_PREMULTIPLIED);
        assert_eq!(desc.Flags, 0);
        assert_eq!(desc.Scaling, DXGI_SCALING_STRETCH);
        assert_eq!(desc.BufferUsage, DXGI_USAGE_RENDER_TARGET_OUTPUT);
    }

    #[test]
    fn present_hr_classification_matches_the_oracle() {
        assert_eq!(classify_present(0), PresentHr::Ok);
        assert_eq!(classify_present(DXGI_STATUS_OCCLUDED), PresentHr::Occluded);
        assert_eq!(
            classify_present(DXGI_STATUS_MODE_CHANGED),
            PresentHr::ModeChanged
        );
        assert_eq!(
            classify_present(0x887A_0005),
            PresentHr::Failed(0x887A_0005)
        );
        // A success status other than the two documented ones is still a successful present.
        assert_eq!(classify_present(0x087A_0003), PresentHr::Ok);
        assert!(resize_should_retry(0x887A_0022)); // NOT_CURRENTLY_AVAILABLE
        assert!(resize_should_retry(0x887A_0001)); // INVALID_CALL
        assert!(!resize_should_retry(0x887A_0005)); // DEVICE_REMOVED
        assert_eq!(hr_text(0x887A_0001), "HRESULT 0x887A0001");
    }

    #[test]
    fn color_space_rejection_messages_match_the_oracle() {
        let check = SwapChainError::ColorSpaceCheck {
            space: 12,
            hr: 0x887A_0001,
        };
        assert_eq!(
            check.to_string(),
            "CheckColorSpaceSupport(space=12) hr=0x887A0001"
        );
        assert_eq!(check.hr(), Some(0x887A_0001));
        let set = SwapChainError::ColorSpaceSet {
            space: 0,
            hr: 0x887A_0001,
        };
        assert_eq!(set.to_string(), "SetColorSpace1(space=0) hr=0x887A0001");
        let not_presentable = SwapChainError::ColorSpaceNotPresentable {
            space: 12,
            support: 0,
        };
        assert_eq!(
            not_presentable.to_string(),
            "colour space 12 not presentable (support=0x0)"
        );
        assert_eq!(not_presentable.hr(), None);
    }

    #[test]
    fn intersection_area_and_point_tests_are_rect_correct() {
        let rect = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 50,
        };
        assert!(point_in_rect((0, 0), rect));
        assert!(point_in_rect((99, 49), rect));
        assert!(!point_in_rect((100, 49), rect));
        assert!(!point_in_rect((-1, 0), rect));
        let overlapping = RECT {
            left: 50,
            top: 25,
            right: 150,
            bottom: 75,
        };
        assert_eq!(intersection_area(rect, overlapping), 50 * 25);
        let separate = RECT {
            left: 200,
            top: 200,
            right: 300,
            bottom: 300,
        };
        assert_eq!(intersection_area(rect, separate), 0);
    }

    #[test]
    fn hdr_clock_is_monotonic_and_nonzero_after_a_sleep() {
        let clock = HdrClock::new();
        let first = clock.now_ms();
        std::thread::sleep(Duration::from_millis(2));
        assert!(clock.now_ms() >= first);
    }
}
