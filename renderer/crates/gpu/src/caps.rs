//! D3D12 capability probe, typed caps and the product graphics gate (W2).
//!
//! This module is the executable form of the prior-art audit's P0.1
//! (`docs/PRIOR-ART-D3D12-2026-12-14.md` §3.1, §6): the device layer used to probe only
//! `OPTIONS5/6/7` and left the version/RDNA4 constraints as prose. It now probes, in one place:
//!
//! * `D3D12_FEATURE_SHADER_MODEL` → [`ShaderModel`] (the "SM 6.8" claim becomes measurable),
//! * `D3D12_FEATURE_SHADER_CACHE` → [`ShaderCacheSupport`] and the persistence mechanism
//!   decision [`ShaderCachePlan`] (the PSO-cache change depends on `LIBRARY`),
//! * `D3D12_FEATURE_D3D12_OPTIONS1` → [`WaveLanes`] (RDNA4 is wave32/64; do not assume 64),
//! * `D3D12_FEATURE_D3D12_OPTIONS12` → [`Options12`] (`EnhancedBarriersSupported` is `FALSE`
//!   without Agility 1.6; the query itself can be unsupported on the OS runtime),
//! * `D3D12_FEATURE_ARCHITECTURE1` → [`ArchitectureInfo`] (UMA/coherency diagnostics), and
//! * the existing `OPTIONS5/6/7` tiers, unchanged.
//!
//! [`DeviceCaps::caps_line`] renders exactly one stable `[dx12-caps] …` evidence line;
//! [`assess_graphics`] decides the product's **hard** graphics requirements and its advisory
//! notes. The split is deliberate: only a capability the shipped renderer cannot work without
//! is a refusal ([`GraphicsFailure`]); everything else is a note ([`GraphicsAdvisory`]) so an
//! optional feature can never fail a session. The only two hard gates are the adapter gate
//! ([`crate::adapter::product_gate`]) and this graphics gate.
//!
//! # RDNA4 and Agility assumptions (explicit)
//!
//! [`RDNA4_ASSUMPTIONS`] states what the product expects from an AMD RDNA4 board, and
//! [`UNUSED_RUNTIME_FEATURES`] lists every feature the product deliberately does **not** use
//! because it needs an Agility SDK that a plugin DLL cannot select inside `javaw.exe`, or is
//! preview-only. No probe below enables a feature; the probe is read-only, and the gate never
//! requires Agility-only or preview functionality. The product floor is lower than the RDNA4
//! expectation: a device that meets [`REQUIRED_FEATURE_LEVEL`],
//! [`REQUIRED_RAYTRACING_TIER`] and [`REQUIRED_SHADER_MODEL`] is accepted (with notes), which
//! keeps the frozen-oracle/parity lane and offscreen probes usable under
//! `DX12_ALLOW_UNSUPPORTED_ADAPTER=1`.
//!
//! The requirement constants are shared by the evidence line, the refusal text and the tests:
//!
//! * [`REQUIRED_FEATURE_LEVEL`] — 12_1; `D3D12CreateDevice` only tries 12_2/12_1 (`DEVICE.md`
//!   §9), and the renderer records FL 12_2-era work.
//! * [`REQUIRED_RAYTRACING_TIER`] — DXR 1.0; RT sun shadows and Ray Regeneration are shipped
//!   features (`docs/PRODUCT.md` §1, all-on default).
//! * [`REQUIRED_SHADER_MODEL`] — 6.5; the owned NRC compute artifacts target `cs_6_5`
//!   (`renderer/crates/shaders/src/catalog.rs`, `TargetProfile::Cs6_5`) and NRC is on in the
//!   shipped profile.
//!
//! # Verification
//!
//! The probe is GPU-only (`DeviceCaps::query`); everything else is pure CPU and unit-tested
//! with fake caps. There is no failure on an optional feature: `enhancedBarriers=FALSE`,
//! a missing shader-cache library and a wave32-only device are all notes, not refusals.

#![allow(unsafe_code)] // ID3D12Device::CheckFeatureSupport; every unsafe block is commented.

use std::fmt;
use std::mem::size_of;

use redstone_diag::{Level, diag};
use windows::Win32::Graphics::Direct3D::{
    D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_2,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D_HIGHEST_SHADER_MODEL, D3D12_FEATURE_ARCHITECTURE1, D3D12_FEATURE_D3D12_OPTIONS1,
    D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_D3D12_OPTIONS6, D3D12_FEATURE_D3D12_OPTIONS7,
    D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_D3D12_OPTIONS21, D3D12_FEATURE_DATA_ARCHITECTURE1,
    D3D12_FEATURE_DATA_D3D12_OPTIONS1, D3D12_FEATURE_DATA_D3D12_OPTIONS5,
    D3D12_FEATURE_DATA_D3D12_OPTIONS6, D3D12_FEATURE_DATA_D3D12_OPTIONS7,
    D3D12_FEATURE_DATA_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS21,
    D3D12_FEATURE_DATA_SHADER_CACHE, D3D12_FEATURE_DATA_SHADER_MODEL, D3D12_FEATURE_SHADER_CACHE,
    D3D12_FEATURE_SHADER_MODEL, D3D12_RAYTRACING_TIER_1_0, ID3D12Device, ID3D12Device5,
};
use windows::core::Interface;

use crate::adapter::AdapterInfo;
use crate::error::hr_code;

/// The evidence-line tag. Exactly one line with this tag is written per device in the accept
/// path; a refusal or the oracle override adds one more line, never one per probe.
pub const CAPS_TAG: &str = "[dx12-caps]";

/// The hard graphics requirement, shared verbatim by the evidence line, the typed refusal and
/// the tests.
///
/// It repeats the adapter requirement on purpose: a graphics refusal crossing JNI must still
/// match the Java `AdapterGate` product message instead of the generic "self-test failed".
pub const PRODUCT_GRAPHICS_REQUIREMENT: &str = "D3D12 FL 12_1, DXR tier 1.0 and shader model 6.5 required \
     (AMD RDNA4 + AMD FidelityFX SDK 2.4 required)";

/// Product floor: the feature level `D3D12CreateDevice` must have produced.
pub const REQUIRED_FEATURE_LEVEL: D3D_FEATURE_LEVEL = D3D_FEATURE_LEVEL_12_1;

/// Product floor: DXR 1.0 (`D3D12_RAYTRACING_TIER_1_0`).
pub const REQUIRED_RAYTRACING_TIER: i32 = D3D12_RAYTRACING_TIER_1_0.0;

/// Product floor: shader model 6.5 (the owned NRC artifacts are `cs_6_5`).
pub const REQUIRED_SHADER_MODEL: ShaderModel = ShaderModel::SM_6_5;

/// The lowest shader model at which the frozen oracle's NRC probe stops warning (< 6.6 means
/// the WMMA backend and possibly the SM 6.6 reference shaders cannot be created). Advisory.
pub const NRC_WMMA_SHADER_MODEL: ShaderModel = ShaderModel::SM_6_6;

/// What the product expects from an AMD RDNA4 board. The gate uses it for **notes** only; the
/// `REQUIRED_*` floor above is what can fail a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rdna4Assumptions {
    /// RDNA4 is a DirectX 12 Ultimate part: FL 12_2.
    pub feature_level: D3D_FEATURE_LEVEL,
    /// The OS D3D12 runtime reports SM 6.8 (`docs/STATUS-26.3-d3d12.md`); Agility would be
    /// needed to go higher, and the product does not use Agility.
    pub shader_model: ShaderModel,
    /// RDNA4 wave32/wave64: the lane range, not a fixed 64.
    pub wave_lane_min: u32,
    /// See [`Rdna4Assumptions::wave_lane_min`].
    pub wave_lane_max: u32,
    /// The product targets discrete RX 9000 / AI PRO boards, not APUs.
    pub discrete: bool,
    /// Enhanced barriers need Agility 1.6, which this host cannot load; legacy barriers stay.
    pub enhanced_barriers: bool,
    /// The renderer never enables Agility-only features in this host.
    pub uses_agility_only_features: bool,
    /// The renderer never enables preview (1.722.x) features.
    pub uses_preview_features: bool,
}

/// The product's RDNA4/graphics assumptions in one typed value.
pub const RDNA4_ASSUMPTIONS: Rdna4Assumptions = Rdna4Assumptions {
    feature_level: D3D_FEATURE_LEVEL_12_2,
    shader_model: ShaderModel::SM_6_8,
    wave_lane_min: 32,
    wave_lane_max: 64,
    discrete: true,
    enhanced_barriers: false,
    uses_agility_only_features: false,
    uses_preview_features: false,
};

/// Features the product deliberately does **not** use **yet**. The second element is the
/// requirement or the reason, kept factual so the list can be re-audited:
///
/// * `D3D12_OPTIONS12` / enhanced barriers are present on the current OS inbox runtime
///   (`docs/DX12-ULTIMATE-ROADMAP-2026-12-14.md` §2); the product still records legacy barriers
///   because the migration has not been measured.
/// * SM 6.9/6.10, DXR 1.2, fence barriers, batched async commands, shader-cache sessions and
///   tight alignment need a runtime newer than the OS inbox runtime. The Independent Devices
///   API (`ID3D12SDKConfiguration1::CreateDeviceFactory`) is the in-process path that is being
///   probed with `dx12host --probe-agility`; it is not used by the product.
/// * Work graphs are retail since Agility SDK 1.613.3 / SM 6.8 and were enabled on RX 9000 by
///   AMD driver 25.10.2. Whether the OS inbox runtime exposes them is measured by the
///   `OPTIONS21` probe (`workGraphs=`); the dispatcher is not written yet.
/// * DXR clustered geometry / partitioned TLAS / indirect AS builds are 1.722-preview only.
pub const UNUSED_RUNTIME_FEATURES: &[(&str, &str)] = &[
    (
        "enhanced-barriers",
        "OPTIONS12 reports support; not migrated (legacy barriers kept)",
    ),
    ("shader-model-6.9", "Agility 1.619+"),
    ("shader-model-6.10", "Agility 1.621+"),
    ("dxr-1.2", "Agility 1.619+ with SM 6.9"),
    ("fence-barriers", "Agility 1.620+"),
    ("tight-alignment", "Agility 1.619.4+"),
    ("batched-async-command-lists", "Agility 1.620+"),
    ("shader-cache-sessions", "Agility 1.620+"),
    ("dxr-clustered-geometry", "Agility 1.722-preview"),
    ("partitioned-tlas", "Agility 1.722-preview"),
    ("indirect-as-builds", "Agility 1.722-preview"),
    (
        "work-graphs",
        "retail since Agility 1.613.3 / SM 6.8; measured by OPTIONS21, no consumer",
    ),
];

/// A shader model with the `D3D_SHADER_MODEL` encoding (`0x68` = 6.8, `0x6A` = 6.10).
///
/// The local newtype keeps the capability layer independent of a particular `windows` crate
/// SDK level (the crate's `D3D_SHADER_MODEL` stops at 6.9 even though the runtime can report
/// newer) and lets [`formats`](crate::device::formats) and tests compare values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ShaderModel(u32);

impl ShaderModel {
    /// `D3D_SHADER_MODEL_NONE`: the query failed or the device reports no shader model.
    pub const NONE: Self = Self(0);
    /// Shader model 5.1 (`0x51`).
    pub const SM_5_1: Self = Self(0x51);
    /// Shader model 6.0 (`0x60`).
    pub const SM_6_0: Self = Self(0x60);
    /// Shader model 6.1 (`0x61`).
    pub const SM_6_1: Self = Self(0x61);
    /// Shader model 6.2 (`0x62`).
    pub const SM_6_2: Self = Self(0x62);
    /// Shader model 6.3 (`0x63`).
    pub const SM_6_3: Self = Self(0x63);
    /// Shader model 6.4 (`0x64`).
    pub const SM_6_4: Self = Self(0x64);
    /// Shader model 6.5 (`0x65`).
    pub const SM_6_5: Self = Self(0x65);
    /// Shader model 6.6 (`0x66`).
    pub const SM_6_6: Self = Self(0x66);
    /// Shader model 6.7 (`0x67`).
    pub const SM_6_7: Self = Self(0x67);
    /// Shader model 6.8 (`0x68`), the OS-runtime ceiling in this host.
    pub const SM_6_8: Self = Self(0x68);
    /// Shader model 6.9 (`0x69`, Agility 1.619+).
    pub const SM_6_9: Self = Self(0x69);
    /// Shader model 6.10 (`0x6A`, Agility 1.621+).
    pub const SM_6_10: Self = Self(0x6A);

    /// Build from a raw `D3D_SHADER_MODEL` value.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw `D3D_SHADER_MODEL` value (0 for `NONE`).
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Whether this shader model is at least `other`.
    pub const fn is_at_least(self, other: Self) -> bool {
        self.0 >= other.0
    }

    /// `"none"`, or the dotted form of the encoding (`"6.8"`, `"6.10"`).
    pub fn text(self) -> String {
        if self.0 == 0 {
            return "none".to_owned();
        }
        format!("{}.{}", self.0 >> 4, self.0 & 0xF)
    }
}

impl fmt::Display for ShaderModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text())
    }
}

/// The `D3D12_SHADER_CACHE_SUPPORT_FLAGS` bits (`D3D12_FEATURE_SHADER_CACHE`).
///
/// The bits are the D3D12 values; the wrappers exist so policy code asks
/// [`ShaderCacheSupport::library`] instead of remembering that `LIBRARY` is `2`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShaderCacheSupport {
    raw: u32,
}

impl ShaderCacheSupport {
    /// `D3D12_SHADER_CACHE_SUPPORT_SINGLE_PSO`.
    const SINGLE_PSO: u32 = 1;
    /// `D3D12_SHADER_CACHE_SUPPORT_LIBRARY`.
    const LIBRARY: u32 = 2;
    /// `D3D12_SHADER_CACHE_SUPPORT_AUTOMATIC_INPROC_CACHE`.
    const AUTOMATIC_INPROC: u32 = 4;
    /// `D3D12_SHADER_CACHE_SUPPORT_AUTOMATIC_DISK_CACHE`.
    const AUTOMATIC_DISK: u32 = 8;
    /// `D3D12_SHADER_CACHE_SUPPORT_DRIVER_MANAGED_CACHE`.
    const DRIVER_MANAGED: u32 = 16;
    /// `D3D12_SHADER_CACHE_SUPPORT_SHADER_CONTROL_CLEAR`.
    const CONTROL_CLEAR: u32 = 32;
    /// `D3D12_SHADER_CACHE_SUPPORT_SHADER_SESSION_DELETE`.
    const SESSION_DELETE: u32 = 64;
    /// Every bit defined by the SDK this crate builds against.
    const KNOWN: u32 = Self::SINGLE_PSO
        | Self::LIBRARY
        | Self::AUTOMATIC_INPROC
        | Self::AUTOMATIC_DISK
        | Self::DRIVER_MANAGED
        | Self::CONTROL_CLEAR
        | Self::SESSION_DELETE;

    /// Build from the raw `SupportFlags` value.
    pub const fn from_raw(raw: u32) -> Self {
        Self { raw }
    }

    /// The raw flag word.
    pub const fn raw(self) -> u32 {
        self.raw
    }

    /// `D3D12_SHADER_CACHE_SUPPORT_SINGLE_PSO`: cached PSO blobs.
    pub const fn single_pso(self) -> bool {
        self.raw & Self::SINGLE_PSO != 0
    }

    /// `D3D12_SHADER_CACHE_SUPPORT_LIBRARY`: `ID3D12PipelineLibrary` persistence.
    pub const fn library(self) -> bool {
        self.raw & Self::LIBRARY != 0
    }

    /// `D3D12_SHADER_CACHE_SUPPORT_AUTOMATIC_INPROC_CACHE`.
    pub const fn automatic_inproc(self) -> bool {
        self.raw & Self::AUTOMATIC_INPROC != 0
    }

    /// `D3D12_SHADER_CACHE_SUPPORT_AUTOMATIC_DISK_CACHE`.
    pub const fn automatic_disk(self) -> bool {
        self.raw & Self::AUTOMATIC_DISK != 0
    }

    /// `D3D12_SHADER_CACHE_SUPPORT_DRIVER_MANAGED_CACHE`.
    pub const fn driver_managed(self) -> bool {
        self.raw & Self::DRIVER_MANAGED != 0
    }

    /// Whether any automatic/driver-managed cache exists (there is nothing to implement).
    pub const fn automatic(self) -> bool {
        self.automatic_inproc() || self.automatic_disk() || self.driver_managed()
    }

    /// `true` when the driver reports no shader cache at all.
    pub const fn is_none(self) -> bool {
        self.raw == 0
    }

    /// The persistence mechanism this driver supports, best first.
    pub const fn plan(self) -> ShaderCachePlan {
        if self.library() {
            ShaderCachePlan::Library
        } else if self.single_pso() {
            ShaderCachePlan::SinglePso
        } else if self.automatic() {
            ShaderCachePlan::Automatic
        } else {
            ShaderCachePlan::None
        }
    }

    /// Comma-separated flag labels for the evidence line (`"none"` when empty).
    pub fn flags_text(self) -> String {
        if self.raw == 0 {
            return "none".to_owned();
        }
        let mut flags = Vec::new();
        if self.single_pso() {
            flags.push("single-pso");
        }
        if self.library() {
            flags.push("library");
        }
        if self.automatic_inproc() {
            flags.push("auto-inproc");
        }
        if self.automatic_disk() {
            flags.push("auto-disk");
        }
        if self.driver_managed() {
            flags.push("driver-managed");
        }
        if self.raw & Self::CONTROL_CLEAR != 0 {
            flags.push("control-clear");
        }
        if self.raw & Self::SESSION_DELETE != 0 {
            flags.push("session-delete");
        }
        let unknown = self.raw & !Self::KNOWN;
        let known = flags.join(",");
        if unknown != 0 {
            if known.is_empty() {
                format!("unknown=0x{unknown:X}")
            } else {
                format!("{known},unknown=0x{unknown:X}")
            }
        } else {
            known
        }
    }
}

/// The PSO-persistence mechanism a driver supports. The first implementation choice is
/// [`ShaderCachePlan::Library`] (`ID3D12PipelineLibrary`), with per-PSO cached blobs as the
/// fallback (`renderer/docs/DEVICE.md` §3.2; prior-art audit §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderCachePlan {
    /// No shader cache: no PSO persistence is possible.
    None,
    /// Only automatic driver/OS caches: nothing for the renderer to serialize.
    Automatic,
    /// `D3D12_SHADER_CACHE_SUPPORT_SINGLE_PSO`: `GetCachedBlob`/`CachedPSO`.
    SinglePso,
    /// `D3D12_SHADER_CACHE_SUPPORT_LIBRARY`: `ID3D12PipelineLibrary`.
    Library,
}

impl ShaderCachePlan {
    /// Stable label for the evidence line and the PSO-cache header.
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Automatic => "automatic",
            Self::SinglePso => "single-pso",
            Self::Library => "library",
        }
    }
}

/// `D3D12_TRI_STATE` as a typed value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TriState {
    /// `D3D12_TRI_STATE_UNKNOWN`.
    #[default]
    Unknown,
    /// `D3D12_TRI_STATE_FALSE`.
    False,
    /// `D3D12_TRI_STATE_TRUE`.
    True,
}

impl TriState {
    /// Map the raw `D3D12_TRI_STATE` value (`-1/0/1`); anything else is `Unknown`.
    pub const fn from_raw(value: i32) -> Self {
        match value {
            0 => Self::False,
            1 => Self::True,
            _ => Self::Unknown,
        }
    }

    /// `"unknown"`, `"false"` or `"true"`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::False => "false",
            Self::True => "true",
        }
    }
}

/// `D3D12_FEATURE_DATA_D3D12_OPTIONS12`, present only when the runtime understands the query.
///
/// The OS runtime can reject the query outright (`None`), which is itself the signal that the
/// OPTIONS12 feature set is unavailable. Enhanced barriers are **measured**, not assumed: the
/// 2026-12-14 host inbox runtime (Windows 11 26H2 build 26300, `D3D12Core.dll` 26100.9818)
/// reports `EnhancedBarriersSupported = TRUE` even with no Agility SDK loaded, so the product's
/// legacy barriers are a choice (not migrated yet), not a runtime limit. The product still keeps
/// legacy barriers; see `docs/DX12-ULTIMATE-ROADMAP-2026-12-14.md` §2/§4.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options12 {
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS12::EnhancedBarriersSupported`.
    pub enhanced_barriers: bool,
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS12::RelaxedFormatCastingSupported`.
    pub relaxed_format_casting: bool,
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS12::MSPrimitivesPipelineStatisticIncludesCulledPrimitives`.
    pub ms_primitives_include_culled: TriState,
}

impl Options12 {
    /// `enhancedBarriers=…` fragment. `yes(runtime)` is the measured 2026-12-14 host state;
    /// `no(no-agility)` keeps the historical spelling for a runtime that does not expose it.
    pub const fn enhanced_barriers_text(self) -> &'static str {
        if self.enhanced_barriers {
            "yes(runtime)"
        } else {
            "no(no-agility)"
        }
    }
}

/// `D3D12_FEATURE_DATA_D3D12_OPTIONS21`: Work Graphs tier (SM 6.8-era retail feature, Agility
/// SDK 1.613.3, AMD RX 9000 driver 25.10.2) and the execute-indirect tier.
///
/// `None` means the runtime rejected the `OPTIONS21` query. A `Some` with
/// `work_graphs_tier == 0` means the runtime knows the query but the driver reports no work
/// graphs. Neither is a refusal: the shipped renderer does not consume work graphs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options21 {
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS21::WorkGraphsTier` (raw enum: 0 = none, 10 = 1.0).
    pub work_graphs_tier: i32,
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS21::ExecuteIndirectTier` (raw enum, 10/11).
    pub execute_indirect_tier: i32,
    /// `SampleCmpGradientAndBiasSupported`.
    pub sample_cmp_gradient_and_bias: bool,
    /// `ExtendedCommandInfoSupported`.
    pub extended_command_info: bool,
}

impl Options21 {
    /// `"1.0"`, `"none"` or an unknown raw tier as `<major>.<minor>`.
    pub fn work_graphs_text(self) -> String {
        if self.work_graphs_tier <= 0 {
            "none".to_owned()
        } else {
            tier_text(self.work_graphs_tier)
        }
    }

    /// `"1.0"`/`"1.1"` for the execute-indirect tier (raw enum 10/11).
    pub fn execute_indirect_text(self) -> String {
        if self.execute_indirect_tier <= 0 {
            "none".to_owned()
        } else {
            tier_text(self.execute_indirect_tier)
        }
    }
}

/// `D3D12_FEATURE_DATA_D3D12_OPTIONS1` (wave support and lane counts).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaveLanes {
    /// `WaveOps`: HLSL wave intrinsics are supported.
    pub wave_ops: bool,
    /// `WaveLaneCountMin`.
    pub lane_count_min: u32,
    /// `WaveLaneCountMax`.
    pub lane_count_max: u32,
    /// `TotalLaneCount` (the wave size a compute dispatch can assume on this device).
    pub total_lane_count: u32,
    /// `ExpandedComputeResourceStates`.
    pub expanded_compute_resource_states: bool,
    /// `Int64ShaderOps`.
    pub int64_shader_ops: bool,
}

impl WaveLanes {
    /// `min..max` fragment (`"32..64"`).
    pub fn range_text(self) -> String {
        format!("{}..{}", self.lane_count_min, self.lane_count_max)
    }

    /// Whether the lane range fits RDNA4's wave32/wave64 expectation.
    pub fn matches_rdna4(self) -> bool {
        self.wave_ops
            && self.lane_count_min >= RDNA4_ASSUMPTIONS.wave_lane_min
            && self.lane_count_max <= RDNA4_ASSUMPTIONS.wave_lane_max
            && self.lane_count_min <= self.lane_count_max
    }
}

/// `D3D12_FEATURE_DATA_ARCHITECTURE1` (UMA/coherency diagnostics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArchitectureInfo {
    /// `UMA`: unified memory with the CPU.
    pub uma: bool,
    /// `CacheCoherentUMA`.
    pub cache_coherent_uma: bool,
    /// `TileBasedRenderer`.
    pub tile_based_renderer: bool,
    /// `IsolatedMMU`.
    pub isolated_mmu: bool,
}

/// The CPU-testable capability summary the device layer exposes.
///
/// The six tier fields are the oracle's original `deviceCapabilities()` inputs and keep their
/// exact semantics/order. The typed fields below them are the P0.1 additions; each is `None`
/// (or [`ShaderModel::NONE`]) when the corresponding query failed, which the evidence line
/// renders explicitly instead of pretending a default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceCaps {
    /// Actual `D3D_FEATURE_LEVEL` returned by the successful creation attempt.
    pub feature_level: D3D_FEATURE_LEVEL,
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS5::RaytracingTier` (0, 10 = 1.0, 11 = 1.1).
    pub raytracing_tier: i32,
    /// Whether `ID3D12Device5` was available *and* DXR tier >= 1.0.
    pub device5: bool,
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS7::MeshShaderTier` (0 or 10).
    pub mesh_shader_tier: i32,
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS6::VariableShadingRateTier` (0/1/2).
    pub vrs_tier: i32,
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS7::SamplerFeedbackTier` (0/90/100).
    pub sampler_feedback_tier: i32,
    /// `D3D12_FEATURE_SHADER_MODEL::HighestShaderModel` (`NONE` when unsupported).
    pub shader_model: ShaderModel,
    /// `D3D12_FEATURE_SHADER_CACHE::SupportFlags` (`None` when unsupported).
    pub shader_cache: Option<ShaderCacheSupport>,
    /// `D3D12_FEATURE_D3D12_OPTIONS12` (`None` when the runtime rejects the query).
    pub options12: Option<Options12>,
    /// `D3D12_FEATURE_D3D12_OPTIONS21` — work graphs + execute-indirect tier (`None` when
    /// the runtime rejects the query). Advisory only: no shipped consumer.
    pub options21: Option<Options21>,
    /// `D3D12_FEATURE_D3D12_OPTIONS1` (`None` when the query fails).
    pub wave_lanes: Option<WaveLanes>,
    /// `D3D12_FEATURE_ARCHITECTURE1` (`None` when the query fails).
    pub architecture: Option<ArchitectureInfo>,
    /// `Some(sdk_version)` when the device was created through the opt-in Agility Independent
    /// Devices factory (`DX12_AGILITY_SDK=1`); `None` means the OS inbox runtime. Evidence only;
    /// it does not change any capability or gate decision.
    pub agility_runtime: Option<u32>,
}

impl DeviceCaps {
    /// Construct from the oracle's tier probes only; the P0.1 fields stay unqueried.
    ///
    /// This is the CPU-testable constructor the existing tests use. The device path calls
    /// [`DeviceCaps::query`], which fills every field from the live device.
    pub fn from_tiers(
        feature_level: D3D_FEATURE_LEVEL,
        raytracing_tier: i32,
        device5: bool,
        mesh_shader_tier: i32,
        vrs_tier: i32,
        sampler_feedback_tier: i32,
    ) -> Self {
        Self {
            feature_level,
            raytracing_tier,
            device5,
            mesh_shader_tier,
            vrs_tier,
            sampler_feedback_tier,
            shader_model: ShaderModel::NONE,
            shader_cache: None,
            options12: None,
            options21: None,
            wave_lanes: None,
            architecture: None,
            agility_runtime: None,
        }
    }

    /// Query every capability block the product cares about. GPU-only.
    ///
    /// A failed query is logged at DEBUG level and leaves its field absent; an optional
    /// feature never fails device creation here (the gate in [`assess_graphics`] decides).
    pub(crate) fn query(device: &ID3D12Device, feature_level: D3D_FEATURE_LEVEL) -> Self {
        let mut raytracing_tier = 0;
        let mut options5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: options5 is a correctly sized, writable feature struct and the device is
        // live for the duration of the call.
        if let Err(error) = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                std::ptr::addr_of_mut!(options5).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32,
            )
        } {
            debug_query_failure("OPTIONS5", &error);
        } else {
            raytracing_tier = options5.RaytracingTier.0;
        }

        let mut mesh_shader_tier = 0;
        let mut sampler_feedback_tier = 0;
        let mut options7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        // SAFETY: options7 is a correctly sized, writable feature struct and the device is
        // live for the duration of the call.
        if let Err(error) = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS7,
                std::ptr::addr_of_mut!(options7).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>() as u32,
            )
        } {
            debug_query_failure("OPTIONS7", &error);
        } else {
            mesh_shader_tier = options7.MeshShaderTier.0;
            sampler_feedback_tier = options7.SamplerFeedbackTier.0;
        }

        let mut vrs_tier = 0;
        let mut options6 = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        // SAFETY: options6 is a correctly sized, writable feature struct and the device is
        // live for the duration of the call.
        if let Err(error) = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS6,
                std::ptr::addr_of_mut!(options6).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS6>() as u32,
            )
        } {
            debug_query_failure("OPTIONS6", &error);
        } else {
            vrs_tier = options6.VariableShadingRateTier.0;
        }

        let device5 =
            raytracing_tier >= REQUIRED_RAYTRACING_TIER && device.cast::<ID3D12Device5>().is_ok();
        Self {
            feature_level,
            raytracing_tier,
            device5,
            mesh_shader_tier,
            vrs_tier,
            sampler_feedback_tier,
            shader_model: query_shader_model(device),
            shader_cache: query_shader_cache(device),
            options12: query_options12(device),
            options21: query_options21(device),
            wave_lanes: query_wave_lanes(device),
            architecture: query_architecture(device),
            agility_runtime: None,
        }
    }

    /// DXR tier in the `major.minor` form the oracle prints (`"1.1"`).
    pub fn dxr_text(&self) -> String {
        tier_text(self.raytracing_tier)
    }

    /// Mesh shader tier as `"1"`/`"none"`.
    pub fn mesh_text(&self) -> &'static str {
        if self.mesh_shader_tier > 0 {
            "1"
        } else {
            "none"
        }
    }

    /// Sampler feedback tier as `"1.0"`/`"0.9"`/`"none"`.
    pub fn sampler_feedback_text(&self) -> &'static str {
        if self.sampler_feedback_tier >= 100 {
            "1.0"
        } else if self.sampler_feedback_tier >= 90 {
            "0.9"
        } else {
            "none"
        }
    }

    /// `runtime=os` / `runtime=agility(621)` evidence token. `agility=` keeps its documented
    /// meaning ("the product uses Agility-only shader/runtime features"); `runtime=` states
    /// which D3D12Core actually created the device.
    pub fn runtime_text(&self) -> String {
        match self.agility_runtime {
            Some(version) => format!("agility({version})"),
            None => "os".to_owned(),
        }
    }

    /// The oracle's `device: FL …` line, without the `[dx12-device]` prefix.
    pub fn summary(&self) -> String {
        format!(
            "device: FL {}, DXR tier {} (device5={}), mesh shader tier {}, VRS tier {}, \
             sampler feedback tier {}",
            feature_level_text(self.feature_level),
            self.dxr_text(),
            if self.device5 { 1 } else { 0 },
            self.mesh_text(),
            self.vrs_tier,
            self.sampler_feedback_text()
        )
    }

    /// The oracle's `deviceCapabilities` string (`Dx12Device.deviceCapabilities()` consumer).
    ///
    /// Unchanged from W2: the Java contract reads this exact field order. The new caps are on
    /// [`DeviceCaps::caps_line`] instead, so this string cannot perturb the JNI handshake.
    pub fn capabilities(&self) -> String {
        format!(
            "featureLevel={};raytracing={};device5={};meshShader={};vrs={};samplerFeedback={}",
            feature_level_text(self.feature_level),
            self.dxr_text(),
            if self.device5 { 1 } else { 0 },
            self.mesh_text(),
            self.vrs_tier,
            self.sampler_feedback_text()
        )
    }

    /// The single `[dx12-caps] …` evidence line.
    ///
    /// Stable, one line, one field per capability, with the gate verdict and advisory codes
    /// embedded so a log grep alone answers "what did this device support, and was it enough?".
    /// The gate is recomputed here, so the line and the refusal can never disagree.
    pub fn caps_line(&self, adapter: &AdapterInfo) -> String {
        let gate = assess_graphics(self);
        let shader_cache = match self.shader_cache {
            Some(cache) => format!(
                "shaderCache=0x{:02X}({}) cachePlan={}",
                cache.raw(),
                cache.flags_text(),
                cache.plan().label()
            ),
            None => "shaderCache=unsupported cachePlan=none".to_owned(),
        };
        let options12 = match self.options12 {
            Some(options) => format!(
                "options12=yes enhancedBarriers={} relaxedFormatCasting={}",
                options.enhanced_barriers_text(),
                yes_no(options.relaxed_format_casting)
            ),
            None => "options12=unsupported enhancedBarriers=no(no-options12)".to_owned(),
        };
        let wave = match self.wave_lanes {
            Some(wave) => format!(
                "waveOps={} wave={} totalLanes={}",
                yes_no(wave.wave_ops),
                wave.range_text(),
                wave.total_lane_count
            ),
            None => "waveOps=unknown wave=unknown totalLanes=0".to_owned(),
        };
        let architecture = match self.architecture {
            Some(architecture) => format!(
                "uma={} cacheCoherentUma={} tileBased={} isolatedMmu={}",
                yes_no(architecture.uma),
                yes_no(architecture.cache_coherent_uma),
                yes_no(architecture.tile_based_renderer),
                yes_no(architecture.isolated_mmu)
            ),
            None => "uma=unknown".to_owned(),
        };
        let options21 = match self.options21 {
            Some(options) => format!(
                "workGraphs={} execIndirect={}",
                options.work_graphs_text(),
                options.execute_indirect_text()
            ),
            None => "workGraphs=unsupported execIndirect=unsupported".to_owned(),
        };
        format!(
            "{CAPS_TAG} fl={} sm={} dxr={} mesh={} vrs={} samplerFeedback={} {shader_cache} \
             {options12} {wave} {architecture} {options21} agility={} preview={} runtime={} gate={} notes={} \
             adapter=\"{}\" luid={}",
            feature_level_text(self.feature_level),
            self.shader_model,
            self.dxr_text(),
            self.mesh_text(),
            self.vrs_tier,
            self.sampler_feedback_text(),
            on_off(RDNA4_ASSUMPTIONS.uses_agility_only_features),
            on_off(RDNA4_ASSUMPTIONS.uses_preview_features),
            self.runtime_text(),
            gate.status_text(),
            gate.notes_text(),
            adapter.name,
            adapter.luid.text()
        )
    }
}

/// One hard product-requirement miss. Only these can refuse a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsFailure {
    /// The device feature level is below [`REQUIRED_FEATURE_LEVEL`].
    FeatureLevel {
        /// Actual feature level.
        actual: D3D_FEATURE_LEVEL,
        /// Required feature level.
        required: D3D_FEATURE_LEVEL,
    },
    /// The DXR tier is below [`REQUIRED_RAYTRACING_TIER`].
    RaytracingTier {
        /// Actual tier.
        actual: i32,
        /// Required tier.
        required: i32,
    },
    /// The shader model is below [`REQUIRED_SHADER_MODEL`].
    ShaderModel {
        /// Actual shader model.
        actual: ShaderModel,
        /// Required shader model.
        required: ShaderModel,
    },
}

impl GraphicsFailure {
    /// Stable short code (`"fl"`, `"dxr"`, `"sm"`) for the evidence line.
    pub const fn code(self) -> &'static str {
        match self {
            Self::FeatureLevel { .. } => "fl",
            Self::RaytracingTier { .. } => "dxr",
            Self::ShaderModel { .. } => "sm",
        }
    }

    /// `code=actual<required` fragment for the caps line and the typed error.
    pub fn text(self) -> String {
        match self {
            Self::FeatureLevel { actual, required } => format!(
                "fl={}<{}",
                feature_level_text(actual),
                feature_level_text(required)
            ),
            Self::RaytracingTier { actual, required } => {
                format!("dxr={}<{}", tier_text(actual), tier_text(required))
            }
            Self::ShaderModel { actual, required } => {
                format!("sm={}<{}", actual.text(), required.text())
            }
        }
    }
}

/// One advisory note: a capability the product would like or expects but does not require.
///
/// Advisories never refuse device creation; they are the executable statement that the
/// product does not depend on Agility-only, preview, or optional performance features.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsAdvisory {
    /// Feature level below the RDNA4 expectation (12_2) but at or above the product floor.
    BelowRdna4FeatureLevel {
        /// Actual feature level.
        actual: D3D_FEATURE_LEVEL,
    },
    /// Shader model below the OS-runtime/RDNA4 expectation (6.8) but at or above the floor.
    BelowRdna4ShaderModel {
        /// Actual shader model.
        actual: ShaderModel,
    },
    /// Shader model below 6.6: the frozen NRC probe warns here (WMMA / SM 6.6 reference
    /// shaders). The Rust NRC path uses `cs_6_5`, so this is still a note, not a refusal.
    BelowNrcWmmaShaderModel {
        /// Actual shader model.
        actual: ShaderModel,
    },
    /// `D3D12_OPTIONS1::WaveOps` is false.
    WaveOpsUnavailable,
    /// The wave lane range is outside RDNA4's wave32/wave64 expectation.
    WaveLanesOutsideRdna4 {
        /// `WaveLaneCountMin`.
        min: u32,
        /// `WaveLaneCountMax`.
        max: u32,
    },
    /// `D3D12_FEATURE_D3D12_OPTIONS1` could not be queried.
    WaveLanesUnavailable,
    /// `D3D12_FEATURE_ARCHITECTURE1` reports UMA; the product targets discrete boards.
    UmaAdapter,
    /// `D3D12_FEATURE_SHADER_CACHE` could not be queried.
    ShaderCacheUnsupported,
    /// The driver has no `LIBRARY` flag; PSO persistence must use cached blobs (or nothing).
    ShaderCacheLibraryUnavailable {
        /// The mechanism the driver does support.
        plan: ShaderCachePlan,
    },
    /// `D3D12_FEATURE_D3D12_OPTIONS12` could not be queried: this runtime predates OPTIONS12.
    /// Enhanced barriers stay unavailable; legacy barriers are used.
    Options12Unsupported,
    /// `OPTIONS12` was queried but reports no enhanced barriers. The product uses legacy
    /// barriers.
    EnhancedBarriersUnavailable,
}

impl GraphicsAdvisory {
    /// Stable short code for the `notes=` field.
    pub const fn code(self) -> &'static str {
        match self {
            Self::BelowRdna4FeatureLevel { .. } => "fl-below-rdna4",
            Self::BelowRdna4ShaderModel { .. } => "sm-below-rdna4",
            Self::BelowNrcWmmaShaderModel { .. } => "sm-below-nrc-wmma",
            Self::WaveOpsUnavailable => "wave-ops-unavailable",
            Self::WaveLanesOutsideRdna4 { .. } => "wave-outside-rdna4",
            Self::WaveLanesUnavailable => "wave-unavailable",
            Self::UmaAdapter => "uma-adapter",
            Self::ShaderCacheUnsupported => "shader-cache-unsupported",
            Self::ShaderCacheLibraryUnavailable { .. } => "shader-cache-library-unavailable",
            Self::Options12Unsupported => "no-options12",
            Self::EnhancedBarriersUnavailable => "no-agility",
        }
    }

    /// Human-readable detail for logs and tests.
    pub fn text(self) -> String {
        match self {
            Self::BelowRdna4FeatureLevel { actual } => format!(
                "feature level {} is below the RDNA4 expectation {}",
                feature_level_text(actual),
                feature_level_text(RDNA4_ASSUMPTIONS.feature_level)
            ),
            Self::BelowRdna4ShaderModel { actual } => format!(
                "shader model {} is below the RDNA4/OS-runtime expectation {}",
                actual.text(),
                RDNA4_ASSUMPTIONS.shader_model.text()
            ),
            Self::BelowNrcWmmaShaderModel { actual } => format!(
                "shader model {} is below {} (NRC WMMA backend unavailable; cs_6_5 artifacts \
                 still supported)",
                actual.text(),
                NRC_WMMA_SHADER_MODEL.text()
            ),
            Self::WaveOpsUnavailable => "D3D12_OPTIONS1 reports no wave ops".to_owned(),
            Self::WaveLanesOutsideRdna4 { min, max } => format!(
                "wave lanes {min}..{max} are outside the RDNA4 expectation {}..{}",
                RDNA4_ASSUMPTIONS.wave_lane_min, RDNA4_ASSUMPTIONS.wave_lane_max
            ),
            Self::WaveLanesUnavailable => {
                "D3D12_OPTIONS1 wave-lane query is unsupported".to_owned()
            }
            Self::UmaAdapter => {
                "the adapter reports UMA memory; the product targets discrete RDNA4".to_owned()
            }
            Self::ShaderCacheUnsupported => {
                "D3D12_FEATURE_SHADER_CACHE is unsupported: no PSO persistence".to_owned()
            }
            Self::ShaderCacheLibraryUnavailable { plan } => format!(
                "shader-cache LIBRARY is unavailable; PSO persistence falls back to {}",
                plan.label()
            ),
            Self::Options12Unsupported => {
                "D3D12_OPTIONS12 is unsupported by this runtime: legacy barriers".to_owned()
            }
            Self::EnhancedBarriersUnavailable => {
                "OPTIONS12 reports no enhanced barriers: legacy barriers".to_owned()
            }
        }
    }
}

/// The product graphics-gate verdict for one [`DeviceCaps`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsGate {
    /// True when no [`GraphicsFailure`] was found. Advisories do not affect acceptance.
    pub accepted: bool,
    /// The hard requirement that was checked (verbatim, for logs and errors).
    pub requirement: &'static str,
    /// Hard failures; empty when accepted.
    pub failures: Vec<GraphicsFailure>,
    /// Non-failing expectations and optional-feature notes.
    pub advisories: Vec<GraphicsAdvisory>,
}

impl GraphicsGate {
    /// `"ok"` or `"refused(<failure codes>)"`.
    pub fn status_text(&self) -> String {
        if self.accepted {
            return "ok".to_owned();
        }
        let codes = self
            .failures
            .iter()
            .map(|failure| failure.code())
            .collect::<Vec<_>>()
            .join(",");
        format!("refused({codes})")
    }

    /// Semicolon-separated `code=actual<required` failures (`"none"` when accepted).
    pub fn failures_text(&self) -> String {
        if self.failures.is_empty() {
            return "none".to_owned();
        }
        self.failures
            .iter()
            .map(|failure| failure.text())
            .collect::<Vec<_>>()
            .join(";")
    }

    /// Comma-separated advisory codes (`"none"` when empty).
    pub fn notes_text(&self) -> String {
        if self.advisories.is_empty() {
            return "none".to_owned();
        }
        self.advisories
            .iter()
            .map(|advisory| advisory.code())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Multi-line human-readable notes, for `dx12host` and error strings.
    pub fn advisory_lines(&self) -> Vec<String> {
        self.advisories
            .iter()
            .map(|advisory| advisory.text())
            .collect()
    }
}

/// Assess [`DeviceCaps`] against the product's hard graphics requirements.
///
/// Pure CPU: no device, no GPU. This is the function the fake-caps tests exercise and the
/// device path calls right after the probe. Only [`GraphicsFailure`]s set `accepted = false`;
/// every optional/Agility-only/preview capability becomes a [`GraphicsAdvisory`] instead.
pub fn assess_graphics(caps: &DeviceCaps) -> GraphicsGate {
    let mut failures = Vec::new();
    if caps.feature_level.0 < REQUIRED_FEATURE_LEVEL.0 {
        failures.push(GraphicsFailure::FeatureLevel {
            actual: caps.feature_level,
            required: REQUIRED_FEATURE_LEVEL,
        });
    }
    if caps.raytracing_tier < REQUIRED_RAYTRACING_TIER {
        failures.push(GraphicsFailure::RaytracingTier {
            actual: caps.raytracing_tier,
            required: REQUIRED_RAYTRACING_TIER,
        });
    }
    if caps.shader_model < REQUIRED_SHADER_MODEL {
        failures.push(GraphicsFailure::ShaderModel {
            actual: caps.shader_model,
            required: REQUIRED_SHADER_MODEL,
        });
    }

    // RDNA4 expectations are notes. Only report them when the hard floor passed, so a refusal
    // is not buried under redundant "below expectation" lines.
    let mut advisories = Vec::new();
    if caps.feature_level.0 >= REQUIRED_FEATURE_LEVEL.0
        && caps.feature_level.0 < RDNA4_ASSUMPTIONS.feature_level.0
    {
        advisories.push(GraphicsAdvisory::BelowRdna4FeatureLevel {
            actual: caps.feature_level,
        });
    }
    if caps.shader_model >= REQUIRED_SHADER_MODEL {
        if caps.shader_model < RDNA4_ASSUMPTIONS.shader_model {
            advisories.push(GraphicsAdvisory::BelowRdna4ShaderModel {
                actual: caps.shader_model,
            });
        }
        if caps.shader_model < NRC_WMMA_SHADER_MODEL {
            advisories.push(GraphicsAdvisory::BelowNrcWmmaShaderModel {
                actual: caps.shader_model,
            });
        }
    }
    match caps.wave_lanes {
        Some(wave) => {
            if !wave.wave_ops {
                advisories.push(GraphicsAdvisory::WaveOpsUnavailable);
            }
            if !wave.matches_rdna4() {
                advisories.push(GraphicsAdvisory::WaveLanesOutsideRdna4 {
                    min: wave.lane_count_min,
                    max: wave.lane_count_max,
                });
            }
        }
        None => advisories.push(GraphicsAdvisory::WaveLanesUnavailable),
    }
    if caps
        .architecture
        .is_some_and(|architecture| architecture.uma && RDNA4_ASSUMPTIONS.discrete)
    {
        advisories.push(GraphicsAdvisory::UmaAdapter);
    }
    match caps.shader_cache {
        Some(cache) => {
            if !cache.library() {
                advisories
                    .push(GraphicsAdvisory::ShaderCacheLibraryUnavailable { plan: cache.plan() });
            }
        }
        None => advisories.push(GraphicsAdvisory::ShaderCacheUnsupported),
    }
    match caps.options12 {
        Some(options) if !options.enhanced_barriers => {
            advisories.push(GraphicsAdvisory::EnhancedBarriersUnavailable);
        }
        Some(_) => {}
        None => advisories.push(GraphicsAdvisory::Options12Unsupported),
    }

    GraphicsGate {
        accepted: failures.is_empty(),
        requirement: PRODUCT_GRAPHICS_REQUIREMENT,
        failures,
        advisories,
    }
}

/// Format a `D3D_FEATURE_LEVEL` exactly like the oracle's `FL %d_%d`.
pub fn feature_level_text(feature_level: D3D_FEATURE_LEVEL) -> String {
    let raw = feature_level.0 as u32;
    format!("{}_{}", (raw >> 12) & 0xF, (raw >> 8) & 0xF)
}

fn tier_text(tier: i32) -> String {
    format!("{}.{}", tier / 10, tier % 10)
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

fn debug_query_failure(block: &'static str, error: &windows::core::Error) {
    diag!(
        Level::Debug,
        "[dx12-device] CheckFeatureSupport({block}) failed: HRESULT 0x{:08X}",
        hr_code(error)
    );
}

fn query_shader_model(device: &ID3D12Device) -> ShaderModel {
    let mut data = D3D12_FEATURE_DATA_SHADER_MODEL {
        HighestShaderModel: D3D_HIGHEST_SHADER_MODEL,
    };
    // SAFETY: `data` is a correctly sized, writable D3D12_FEATURE_DATA_SHADER_MODEL and the
    // device is live for the whole call.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_SHADER_MODEL,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32,
        )
    } {
        Ok(()) => ShaderModel::from_raw(data.HighestShaderModel.0.max(0) as u32),
        Err(error) => {
            debug_query_failure("SHADER_MODEL", &error);
            ShaderModel::NONE
        }
    }
}

fn query_shader_cache(device: &ID3D12Device) -> Option<ShaderCacheSupport> {
    let mut data = D3D12_FEATURE_DATA_SHADER_CACHE::default();
    // SAFETY: `data` is a correctly sized, writable D3D12_FEATURE_DATA_SHADER_CACHE and the
    // device is live for the whole call.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_SHADER_CACHE,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_SHADER_CACHE>() as u32,
        )
    } {
        Ok(()) => Some(ShaderCacheSupport::from_raw(
            data.SupportFlags.0.max(0) as u32
        )),
        Err(error) => {
            debug_query_failure("SHADER_CACHE", &error);
            None
        }
    }
}

fn query_options12(device: &ID3D12Device) -> Option<Options12> {
    let mut data = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: `data` is a correctly sized, writable D3D12_FEATURE_DATA_D3D12_OPTIONS12 and the
    // device is live for the whole call. An older runtime rejects the query with E_INVALIDARG;
    // that is the expected OS-runtime case and is reported as `None`.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS12,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
        )
    } {
        Ok(()) => Some(Options12 {
            enhanced_barriers: data.EnhancedBarriersSupported.as_bool(),
            relaxed_format_casting: data.RelaxedFormatCastingSupported.as_bool(),
            ms_primitives_include_culled: TriState::from_raw(
                data.MSPrimitivesPipelineStatisticIncludesCulledPrimitives.0,
            ),
        }),
        Err(error) => {
            debug_query_failure("OPTIONS12", &error);
            None
        }
    }
}

fn query_options21(device: &ID3D12Device) -> Option<Options21> {
    let mut data = D3D12_FEATURE_DATA_D3D12_OPTIONS21::default();
    // SAFETY: `data` is a correctly sized, writable D3D12_FEATURE_DATA_D3D12_OPTIONS21 and the
    // device is live for the whole call. A runtime that predates work graphs rejects the query
    // with E_INVALIDARG; that is reported as `None`, not as a failure.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS21,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS21>() as u32,
        )
    } {
        Ok(()) => Some(Options21 {
            work_graphs_tier: data.WorkGraphsTier.0,
            execute_indirect_tier: data.ExecuteIndirectTier.0,
            sample_cmp_gradient_and_bias: data.SampleCmpGradientAndBiasSupported.as_bool(),
            extended_command_info: data.ExtendedCommandInfoSupported.as_bool(),
        }),
        Err(error) => {
            debug_query_failure("OPTIONS21", &error);
            None
        }
    }
}

fn query_wave_lanes(device: &ID3D12Device) -> Option<WaveLanes> {
    let mut data = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    // SAFETY: `data` is a correctly sized, writable D3D12_FEATURE_DATA_D3D12_OPTIONS1 and the
    // device is live for the whole call.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS1,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>() as u32,
        )
    } {
        Ok(()) => Some(WaveLanes {
            wave_ops: data.WaveOps.as_bool(),
            lane_count_min: data.WaveLaneCountMin,
            lane_count_max: data.WaveLaneCountMax,
            total_lane_count: data.TotalLaneCount,
            expanded_compute_resource_states: data.ExpandedComputeResourceStates.as_bool(),
            int64_shader_ops: data.Int64ShaderOps.as_bool(),
        }),
        Err(error) => {
            debug_query_failure("OPTIONS1", &error);
            None
        }
    }
}

fn query_architecture(device: &ID3D12Device) -> Option<ArchitectureInfo> {
    let mut data = D3D12_FEATURE_DATA_ARCHITECTURE1 {
        NodeIndex: 0,
        ..Default::default()
    };
    // SAFETY: `data` is a correctly sized, writable D3D12_FEATURE_DATA_ARCHITECTURE1 and the
    // device is live for the whole call. NodeIndex 0 is single-node, the product target.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_ARCHITECTURE1,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_ARCHITECTURE1>() as u32,
        )
    } {
        Ok(()) => Some(ArchitectureInfo {
            uma: data.UMA.as_bool(),
            cache_coherent_uma: data.CacheCoherentUMA.as_bool(),
            tile_based_renderer: data.TileBasedRenderer.as_bool(),
            isolated_mmu: data.IsolatedMMU.as_bool(),
        }),
        Err(error) => {
            debug_query_failure("ARCHITECTURE1", &error);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{AMD_VENDOR_ID, AdapterLuid};

    fn adapter(name: &str) -> AdapterInfo {
        AdapterInfo {
            index: 0,
            name: name.to_owned(),
            vendor_id: AMD_VENDOR_ID,
            device_id: 0x7550,
            sub_sys_id: 0,
            revision: 0,
            dedicated_video_memory: 16 * 1024 * 1024 * 1024,
            dedicated_system_memory: 0,
            shared_system_memory: 0,
            luid: AdapterLuid {
                low_part: 0x0000_4566,
                high_part: 0,
            },
            flags: 0,
        }
    }

    fn rdna4_caps() -> DeviceCaps {
        DeviceCaps {
            shader_model: ShaderModel::SM_6_8,
            shader_cache: Some(ShaderCacheSupport::from_raw(0x1F)),
            options12: Some(Options12 {
                enhanced_barriers: false,
                relaxed_format_casting: false,
                ms_primitives_include_culled: TriState::Unknown,
            }),
            options21: Some(Options21 {
                work_graphs_tier: 10,
                execute_indirect_tier: 11,
                sample_cmp_gradient_and_bias: true,
                extended_command_info: true,
            }),
            wave_lanes: Some(WaveLanes {
                wave_ops: true,
                lane_count_min: 32,
                lane_count_max: 64,
                total_lane_count: 128,
                expanded_compute_resource_states: true,
                int64_shader_ops: true,
            }),
            architecture: Some(ArchitectureInfo {
                uma: false,
                cache_coherent_uma: false,
                tile_based_renderer: false,
                isolated_mmu: true,
            }),
            ..DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_2, 11, true, 10, 1, 100)
        }
    }

    #[test]
    fn shader_model_text_uses_the_d3d_encoding() {
        assert_eq!(ShaderModel::NONE.text(), "none");
        assert_eq!(ShaderModel::SM_5_1.text(), "5.1");
        assert_eq!(ShaderModel::SM_6_0.text(), "6.0");
        assert_eq!(ShaderModel::SM_6_5.text(), "6.5");
        assert_eq!(ShaderModel::SM_6_8.text(), "6.8");
        assert_eq!(ShaderModel::SM_6_9.text(), "6.9");
        assert_eq!(ShaderModel::SM_6_10.text(), "6.10");
        assert_eq!(ShaderModel::SM_6_10.to_string(), "6.10");
        assert!(ShaderModel::SM_6_8.is_at_least(ShaderModel::SM_6_5));
        assert!(!ShaderModel::SM_6_3.is_at_least(ShaderModel::SM_6_5));
        assert_eq!(ShaderModel::from_raw(0x68), ShaderModel::SM_6_8);
        assert_eq!(ShaderModel::SM_6_8.raw(), 0x68);
    }

    #[test]
    fn shader_cache_bits_and_plan_are_decoded() {
        let full = ShaderCacheSupport::from_raw(0x1F);
        assert!(full.single_pso());
        assert!(full.library());
        assert!(full.automatic_inproc());
        assert!(full.automatic_disk());
        assert!(full.driver_managed());
        assert!(full.automatic());
        assert_eq!(full.plan(), ShaderCachePlan::Library);
        assert_eq!(
            full.flags_text(),
            "single-pso,library,auto-inproc,auto-disk,driver-managed"
        );

        let single = ShaderCacheSupport::from_raw(1);
        assert!(!single.library());
        assert_eq!(single.plan(), ShaderCachePlan::SinglePso);
        assert_eq!(single.flags_text(), "single-pso");

        let automatic = ShaderCacheSupport::from_raw(8);
        assert_eq!(automatic.plan(), ShaderCachePlan::Automatic);

        let none = ShaderCacheSupport::default();
        assert!(none.is_none());
        assert_eq!(none.plan(), ShaderCachePlan::None);
        assert_eq!(none.flags_text(), "none");

        // Unknown high bits are preserved in the text instead of silently dropped.
        let future = ShaderCacheSupport::from_raw(0x81);
        assert_eq!(future.flags_text(), "single-pso,unknown=0x80");
        let only_unknown = ShaderCacheSupport::from_raw(0x80);
        assert_eq!(only_unknown.flags_text(), "unknown=0x80");
    }

    #[test]
    fn tri_state_maps_the_d3d12_values() {
        assert_eq!(TriState::from_raw(-1), TriState::Unknown);
        assert_eq!(TriState::from_raw(0), TriState::False);
        assert_eq!(TriState::from_raw(1), TriState::True);
        assert_eq!(TriState::from_raw(7), TriState::Unknown);
        assert_eq!(TriState::Unknown.label(), "unknown");
        assert_eq!(TriState::False.label(), "false");
        assert_eq!(TriState::True.label(), "true");
    }

    #[test]
    fn feature_level_text_matches_the_oracle_pair() {
        assert_eq!(feature_level_text(D3D_FEATURE_LEVEL_12_2), "12_2");
        assert_eq!(feature_level_text(D3D_FEATURE_LEVEL_12_1), "12_1");
    }

    #[test]
    fn caps_summary_matches_the_manifest_acceptance_line() {
        let caps = DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_2, 10, true, 10, 1, 100);
        assert_eq!(
            caps.summary(),
            "device: FL 12_2, DXR tier 1.0 (device5=1), mesh shader tier 1, VRS tier 1, \
             sampler feedback tier 1.0"
        );
        assert_eq!(
            caps.capabilities(),
            "featureLevel=12_2;raytracing=1.0;device5=1;meshShader=1;vrs=1;samplerFeedback=1.0"
        );
    }

    #[test]
    fn caps_summary_represents_absent_tiers_as_none() {
        let caps = DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_1, 0, false, 0, 0, 0);
        assert_eq!(
            caps.summary(),
            "device: FL 12_1, DXR tier 0.0 (device5=0), mesh shader tier none, VRS tier 0, \
             sampler feedback tier none"
        );
        assert_eq!(
            caps.capabilities(),
            "featureLevel=12_1;raytracing=0.0;device5=0;meshShader=none;vrs=0;samplerFeedback=none"
        );
    }

    #[test]
    fn sampler_feedback_tier_0_9_is_reported_as_0_9() {
        let caps = DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_2, 11, true, 10, 2, 90);
        assert_eq!(caps.raytracing_tier / 10, 1);
        assert_eq!(caps.raytracing_tier % 10, 1);
        assert!(caps.summary().contains("sampler feedback tier 0.9"));
    }

    #[test]
    fn caps_line_is_exactly_one_stable_line() {
        let caps = rdna4_caps();
        let line = caps.caps_line(&adapter("AMD Radeon RX 9070 XT"));
        assert_eq!(
            line,
            "[dx12-caps] fl=12_2 sm=6.8 dxr=1.1 mesh=1 vrs=1 samplerFeedback=1.0 \
             shaderCache=0x1F(single-pso,library,auto-inproc,auto-disk,driver-managed) \
             cachePlan=library options12=yes enhancedBarriers=no(no-agility) \
             relaxedFormatCasting=no waveOps=yes wave=32..64 totalLanes=128 uma=no \
             cacheCoherentUma=no tileBased=no isolatedMmu=yes workGraphs=1.0 execIndirect=1.1 \
             agility=off preview=off runtime=os gate=ok \
             notes=no-agility adapter=\"AMD Radeon RX 9070 XT\" luid=0000456600000000"
        );
        assert_eq!(line.matches(CAPS_TAG).count(), 1);
        assert!(!line.contains('\n'));
    }

    #[test]
    fn absent_optional_queries_are_rendered_explicitly() {
        let caps = DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_2, 11, true, 10, 0, 0);
        let line = caps.caps_line(&adapter("AMD Radeon RX 9070 XT"));
        assert!(line.contains("sm=none"), "{line}");
        assert!(
            line.contains("shaderCache=unsupported cachePlan=none"),
            "{line}"
        );
        assert!(
            line.contains("options12=unsupported enhancedBarriers=no(no-options12)"),
            "{line}"
        );
        assert!(line.contains("waveOps=unknown wave=unknown"), "{line}");
        assert!(line.contains("uma=unknown"), "{line}");
        assert!(
            line.contains("workGraphs=unsupported execIndirect=unsupported"),
            "{line}"
        );
        assert!(line.contains("gate=refused(sm)"), "{line}");
        assert!(
            line.contains("notes=wave-unavailable,shader-cache-unsupported,no-options12"),
            "{line}"
        );
    }

    #[test]
    fn options21_work_graphs_are_reported_without_becoming_a_gate() {
        let caps = rdna4_caps();
        let options21 = caps.options21.expect("rdna4_caps carries OPTIONS21");
        assert_eq!(options21.work_graphs_text(), "1.0");
        assert_eq!(options21.execute_indirect_text(), "1.1");
        assert!(options21.sample_cmp_gradient_and_bias);
        assert!(options21.extended_command_info);
        let none = Options21::default();
        assert_eq!(none.work_graphs_text(), "none");
        assert_eq!(none.execute_indirect_text(), "none");
        // Support is informational only: no advisory code and the gate stays accepted.
        let gate = assess_graphics(&caps);
        assert!(gate.accepted);
        assert_eq!(gate.notes_text(), "no-agility");
    }

    #[test]
    fn runtime_text_names_the_actual_d3d12core() {
        let mut caps = rdna4_caps();
        assert_eq!(caps.runtime_text(), "os");
        caps.agility_runtime = Some(621);
        assert_eq!(caps.runtime_text(), "agility(621)");
        let line = caps.caps_line(&adapter("AMD Radeon RX 9070 XT"));
        assert!(line.contains("runtime=agility(621)"), "{line}");
        assert!(line.contains("agility=off"), "{line}");
    }

    #[test]
    fn enhanced_barrier_text_distinguishes_runtime_support_from_agility() {
        let yes = Options12 {
            enhanced_barriers: true,
            ..Options12::default()
        };
        assert_eq!(yes.enhanced_barriers_text(), "yes(runtime)");
        assert_eq!(
            Options12::default().enhanced_barriers_text(),
            "no(no-agility)"
        );
    }

    #[test]
    fn full_rdna4_caps_pass_the_gate_with_only_the_agility_note() {
        let gate = assess_graphics(&rdna4_caps());
        assert!(gate.accepted, "{gate:?}");
        assert_eq!(gate.requirement, PRODUCT_GRAPHICS_REQUIREMENT);
        assert!(gate.failures.is_empty());
        assert_eq!(
            gate.advisories,
            vec![GraphicsAdvisory::EnhancedBarriersUnavailable]
        );
        assert_eq!(gate.notes_text(), "no-agility");
        assert_eq!(gate.failures_text(), "none");
        assert_eq!(gate.status_text(), "ok");
    }

    #[test]
    fn missing_dxr_and_shader_model_are_the_only_refusals_that_matter_here() {
        let caps = DeviceCaps {
            shader_model: ShaderModel::SM_6_0,
            shader_cache: Some(ShaderCacheSupport::from_raw(0x1F)),
            options12: Some(Options12 {
                enhanced_barriers: false,
                relaxed_format_casting: false,
                ms_primitives_include_culled: TriState::Unknown,
            }),
            wave_lanes: Some(WaveLanes {
                wave_ops: true,
                lane_count_min: 32,
                lane_count_max: 64,
                total_lane_count: 64,
                expanded_compute_resource_states: true,
                int64_shader_ops: true,
            }),
            architecture: Some(ArchitectureInfo::default()),
            ..DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_1, 0, false, 10, 0, 0)
        };
        let gate = assess_graphics(&caps);
        assert!(!gate.accepted);
        assert_eq!(
            gate.failures,
            vec![
                GraphicsFailure::RaytracingTier {
                    actual: 0,
                    required: 10,
                },
                GraphicsFailure::ShaderModel {
                    actual: ShaderModel::SM_6_0,
                    required: ShaderModel::SM_6_5,
                },
            ]
        );
        assert_eq!(gate.status_text(), "refused(dxr,sm)");
        assert_eq!(gate.failures_text(), "dxr=0.0<1.0;sm=6.0<6.5");
        // The feature level passed the floor but is below the RDNA4 expectation.
        assert_eq!(
            gate.advisories[0],
            GraphicsAdvisory::BelowRdna4FeatureLevel {
                actual: D3D_FEATURE_LEVEL_12_1
            }
        );
    }

    #[test]
    fn below_12_1_feature_level_is_refused() {
        let older = DeviceCaps {
            feature_level: D3D_FEATURE_LEVEL::default(),
            shader_model: ShaderModel::SM_6_8,
            ..DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_1, 10, true, 10, 0, 0)
        };
        // D3D_FEATURE_LEVEL::default() is 0 (9_1); the gate must refuse it.
        let gate = assess_graphics(&older);
        assert!(!gate.accepted);
        assert_eq!(
            gate.failures,
            vec![GraphicsFailure::FeatureLevel {
                actual: D3D_FEATURE_LEVEL::default(),
                required: D3D_FEATURE_LEVEL_12_1,
            }]
        );
    }

    #[test]
    fn optional_and_agility_only_features_never_refuse_the_device() {
        // No shader-cache LIBRARY, no OPTIONS12 at all, a wave32-only wave range and a UMA
        // adapter: every one is a note. This is the "fail/refuse only where the product
        // requires" contract in one test.
        let caps = DeviceCaps {
            shader_model: ShaderModel::SM_6_6,
            shader_cache: Some(ShaderCacheSupport::from_raw(1)),
            options12: None,
            wave_lanes: Some(WaveLanes {
                wave_ops: true,
                lane_count_min: 64,
                lane_count_max: 128,
                total_lane_count: 128,
                expanded_compute_resource_states: false,
                int64_shader_ops: false,
            }),
            architecture: Some(ArchitectureInfo {
                uma: true,
                cache_coherent_uma: false,
                tile_based_renderer: false,
                isolated_mmu: true,
            }),
            ..DeviceCaps::from_tiers(D3D_FEATURE_LEVEL_12_2, 10, true, 10, 1, 0)
        };
        let gate = assess_graphics(&caps);
        assert!(gate.accepted, "{gate:?}");
        assert_eq!(
            gate.advisories,
            vec![
                GraphicsAdvisory::BelowRdna4ShaderModel {
                    actual: ShaderModel::SM_6_6
                },
                GraphicsAdvisory::WaveLanesOutsideRdna4 { min: 64, max: 128 },
                GraphicsAdvisory::UmaAdapter,
                GraphicsAdvisory::ShaderCacheLibraryUnavailable {
                    plan: ShaderCachePlan::SinglePso
                },
                GraphicsAdvisory::Options12Unsupported,
            ]
        );
        assert_eq!(
            gate.notes_text(),
            "sm-below-rdna4,wave-outside-rdna4,uma-adapter,\
             shader-cache-library-unavailable,no-options12"
        );
    }

    #[test]
    fn nrc_wmma_shader_model_is_a_note_not_a_refusal() {
        let caps = DeviceCaps {
            shader_model: ShaderModel::SM_6_5,
            ..rdna4_caps()
        };
        let gate = assess_graphics(&caps);
        assert!(gate.accepted);
        assert!(
            gate.advisories
                .contains(&GraphicsAdvisory::BelowRdna4ShaderModel {
                    actual: ShaderModel::SM_6_5
                })
        );
        assert!(
            gate.advisories
                .contains(&GraphicsAdvisory::BelowNrcWmmaShaderModel {
                    actual: ShaderModel::SM_6_5
                })
        );
    }

    #[test]
    fn the_requirement_names_every_hard_cap_and_the_product() {
        for needle in [
            "12_1",
            "DXR tier 1.0",
            "shader model 6.5",
            crate::adapter::PRODUCT_REQUIREMENT,
        ] {
            assert!(
                PRODUCT_GRAPHICS_REQUIREMENT.contains(needle),
                "{PRODUCT_GRAPHICS_REQUIREMENT} missing {needle}"
            );
        }
    }

    #[test]
    fn the_unused_feature_list_keeps_agility_and_preview_out_of_the_product() {
        for needle in [
            "enhanced-barriers",
            "shader-model-6.9",
            "dxr-1.2",
            "dxr-clustered-geometry",
            "partitioned-tlas",
            "indirect-as-builds",
        ] {
            assert!(
                UNUSED_RUNTIME_FEATURES
                    .iter()
                    .any(|(name, _)| *name == needle),
                "missing {needle}"
            );
        }
        const {
            assert!(!RDNA4_ASSUMPTIONS.uses_agility_only_features);
            assert!(!RDNA4_ASSUMPTIONS.uses_preview_features);
            assert!(!RDNA4_ASSUMPTIONS.enhanced_barriers);
        }
    }
}
