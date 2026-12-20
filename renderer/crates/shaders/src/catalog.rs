//! Typed catalog of every shader the Redstone renderer knows about (W1).
//!
//! # Two tiers
//!
//! * [`ALL_SHADERS`] — **authored** HLSL that lives in this crate
//!   (`renderer/crates/shaders/hlsl/*.hlsl`) and is embedded here with
//!   [`include_str!`]. W7 moved the last three RT libraries out of the frozen
//!   C++ tree, so this crate is now the only source of truth; the
//!   present/HUD/HDR/CAS/custom frame-generation family was already extracted by
//!   the 2026-12-14 follow-up. The catalog exposes each source's entry points,
//!   profile, compile path and a stable content hash.
//! * [`PENDING_SHADERS`] — stages and artifacts that deliberately have **no**
//!   authored `.hlsl` here. Either the stage is already a documented Rust
//!   rewrite (the C++ literal stays the pinned oracle reference at tag
//!   `cpp-reference-2026-12-13`; copying it would create a second source of
//!   truth) or it is a checked-in DXIL blob with no generator that must be
//!   replaced or dropped. Each row carries a [`PendingDisposition`] and a
//!   re-derivable [`PendingPin`]. No text is copied into Rust.
//!
//! # Source of truth
//!
//! The authored shader sources live under `renderer/crates/shaders/hlsl/`.
//! Before W7 the same text also lived in the frozen C++ tree, which embedded it
//! into generated headers:
//!
//! ```text
//! renderer/crates/shaders/hlsl/rt_sun_cone_shadow.hlsl == native/shaders/rt_sun_cone_shadow.hlsl
//! renderer/crates/shaders/hlsl/rt_lighting.hlsl        == native/shaders/rt_lighting.hlsl
//! renderer/crates/shaders/hlsl/rt_reflections.hlsl     == native/shaders/rt_reflections.hlsl
//! renderer/crates/shaders/hlsl/nrc_gi.hlsl             == native/shaders/nrc_gi.hlsl (pinned copy)
//! native/shaders/*.hlsl --embed-hlsl.ps1/embed-nrc.ps1--> native/src/*_hlsl.h (generated)
//! native/src/dx12_blit_shaders.h        --(2026-12-14)--> renderer/crates/shaders/hlsl/blit*.hlsl
//! ```
//!
//! [`cpp_header`](ShaderDesc::cpp_header) and [`generator`](ShaderDesc::generator)
//! keep those historical paths as provenance into the frozen tag; the files
//! themselves were deleted with the C++ tree at W7. [`oracle_header_sync`] still
//! compares the catalog's recorded C++ `source sha256` against the embedded
//! source, which is how the stale NRC header remains documented.
//!
//! # Hash choice
//!
//! [`hash`] is FNV-1a 64 over newline-normalised source
//! ([`crate::digest::fnv1a64`]). [`source_sha256`] is the oracle-compatible
//! SHA-256 used for provenance comparison. Both run without DXC, a GPU, or any
//! external crate.

use crate::digest::{fnv1a64, normalize_newlines, sha256_hex};

/// Stable identifier of an authored shader.
///
/// The variant order is the [`ALL_SHADERS`] table order. The slug is the stable
/// diagnostic/string form (snake_case, same stem as the `.hlsl` file).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ShaderId {
    /// Sun-cone soft-shadow visibility mask (`rt_sun_cone_shadow.hlsl`).
    RtSunConeShadow,
    /// Radiance / RTGI library (`rt_lighting.hlsl`).
    RtLighting,
    /// Water reflections library (`rt_reflections.hlsl`).
    RtReflections,
    /// Neural radiance cache GI compute library (`nrc_gi.hlsl`), owned by W5.
    NrcGi,
    /// Ray Regeneration legacy prepare (`rr_prepare.hlsl`, W5.6).
    RrPrepare,
    /// Ray Regeneration direct-diffuse prepare from the shared G-buffer (`rr_gbuffer_prepare.hlsl`).
    RrGbufferPrepare,
    /// Ray Regeneration direct-diffuse radiance → visibility resolve (`rr_gbuffer_resolve.hlsl`).
    RrGbufferResolve,
    /// DXR smoke-test library (the W4.0 self-test; was `redstone-rt/src/dxr/smoke.hlsl`).
    DxrSmoke,
    /// Synthetic sun-mask probe library (the W4.1 numeric self-test; was
    /// `redstone-rt/src/sun_mask.hlsl`).
    SunMaskProbe,
    /// Canonical RT G-buffer guide set (`rt_gbuffer.hlsl`, W4.7).
    RtGbuffer,
    /// Hand-denoiser spatial cross-bilateral pass (`rt_hand_denoise_spatial.hlsl`, W4.8).
    HandDenoiseSpatial,
    /// Hand-denoiser temporal reprojection pass (`rt_hand_denoise_temporal.hlsl`, W4.8).
    HandDenoiseTemporal,
    /// Shared capture motion-vector + depth-copy compute (`hlsl/ffx/mv_cs.hlsl`, W5.2).
    MvCs,
    /// Fullscreen-triangle vertex shader for the present/HUD draws (`hlsl/blit_vs.hlsl`, W3).
    ///
    /// The oracle's `kBlitVS` consumes a POSITION/TEXCOORD quad; the port feeds the same
    /// interpolation from three `SV_VertexID` vertices. That is the one **intentional** text
    /// difference in the present family (`tests/parity.rs` pins it as such).
    BlitVs,
    /// SDR bilinear present pixel shader (`hlsl/blit_ps.hlsl`, W3) — the oracle's `kBlitPS`.
    BlitPs,
    /// SDR premultiplied-alpha HUD overlay (`hlsl/blit_hud_ps.hlsl`, W5.8).
    ///
    /// Byte-identical to [`Self::BlitPs`] (the oracle's `kBlitHudPS` is character-for-character
    /// `kBlitPS`); only the PSO's `(ONE, INV_SRC_ALPHA)` blend state differs.
    BlitHudPs,
    /// SDR 5-tap CAS/unsharp upscale (`hlsl/blit_sharpen_ps.hlsl`, W5.8).
    BlitSharpenPs,
    /// HDR10 (PQ/Rec.2020) present (`hlsl/blit_hdr_ps.hlsl`, W5.8).
    BlitHdrPs,
    /// HDR10 + CAS present (`hlsl/blit_hdr_sharpen_ps.hlsl`, W5.8).
    BlitHdrSharpenPs,
    /// HDR10 premultiplied-alpha HUD overlay (`hlsl/blit_hdr_hud_ps.hlsl`, W5.8).
    BlitHdrHudPs,
    /// Custom SDR frame-generation lerp (`hlsl/framegen_ps.hlsl`; no Rust consumer yet).
    FrameGenPs,
    /// Custom HDR10 frame-generation PQ-space lerp (`hlsl/framegen_hdr_ps.hlsl`; no consumer yet).
    FrameGenHdrPs,
    /// True surface-class mask (`rt_surface_class.hlsl`): one primary-coverage ray for the
    /// reversed-Z far band that a depth epsilon cannot classify.
    RtSurfaceClass,
    /// Opt-in client DXR path tracer (`rt_path_trace.hlsl`): direct/indirect diffuse and
    /// specular signals over the existing main and water TLASes, denoised by four-signal RR.
    /// Still default-off while its material/geometry contract is completed.
    RtPathTrace,
}

impl ShaderId {
    /// Every authored shader, in table order.
    pub const ALL: [Self; 24] = [
        Self::RtSunConeShadow,
        Self::RtLighting,
        Self::RtReflections,
        Self::NrcGi,
        Self::RrPrepare,
        Self::RrGbufferPrepare,
        Self::RrGbufferResolve,
        Self::DxrSmoke,
        Self::SunMaskProbe,
        Self::RtGbuffer,
        Self::HandDenoiseSpatial,
        Self::HandDenoiseTemporal,
        Self::MvCs,
        // The present/HUD/frame-generation family, extracted from `dx12_blit_shaders.h` by the
        // 2026-12-14 shader-followup so deleting `native/` no longer loses their text.
        Self::BlitVs,
        Self::BlitPs,
        Self::BlitHudPs,
        Self::BlitSharpenPs,
        Self::BlitHdrPs,
        Self::BlitHdrSharpenPs,
        Self::BlitHdrHudPs,
        Self::FrameGenPs,
        Self::FrameGenHdrPs,
        Self::RtSurfaceClass,
        Self::RtPathTrace,
    ];

    /// Stable snake_case slug (`"rt_sun_cone_shadow"`).
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::RtSunConeShadow => "rt_sun_cone_shadow",
            Self::RtLighting => "rt_lighting",
            Self::RtReflections => "rt_reflections",
            Self::NrcGi => "nrc_gi",
            Self::RrPrepare => "rr_prepare",
            Self::RrGbufferPrepare => "rr_gbuffer_prepare",
            Self::RrGbufferResolve => "rr_gbuffer_resolve",
            Self::DxrSmoke => "dxr_smoke",
            Self::SunMaskProbe => "sun_mask_probe",
            Self::RtGbuffer => "rt_gbuffer",
            Self::HandDenoiseSpatial => "rt_hand_denoise_spatial",
            Self::HandDenoiseTemporal => "rt_hand_denoise_temporal",
            Self::MvCs => "mv_cs",
            Self::BlitVs => "blit_vs",
            Self::BlitPs => "blit_ps",
            Self::BlitHudPs => "blit_hud_ps",
            Self::BlitSharpenPs => "blit_sharpen_ps",
            Self::BlitHdrPs => "blit_hdr_ps",
            Self::BlitHdrSharpenPs => "blit_hdr_sharpen_ps",
            Self::BlitHdrHudPs => "blit_hdr_hud_ps",
            Self::FrameGenPs => "framegen_ps",
            Self::FrameGenHdrPs => "framegen_hdr_ps",
            Self::RtSurfaceClass => "rt_surface_class",
            Self::RtPathTrace => "rt_path_trace",
        }
    }
}

impl std::fmt::Display for ShaderId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.slug())
    }
}

/// Shader model / target profile passed to the compiler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetProfile {
    /// DXIL ray-tracing library, DXC `-T lib_6_3`.
    Lib6_3,
    /// DXIL compute shader, DXC `-T cs_6_0` (the RT guide/denoise passes).
    Cs6_0,
    /// DXBC vertex shader, `D3DCompile` target `vs_5_1`.
    Vs5_1,
    /// DXBC pixel shader, `D3DCompile` target `ps_5_1`.
    Ps5_1,
    /// DXBC compute shader, `D3DCompile` target `cs_5_1`.
    Cs5_1,
    /// DXIL compute shader, DXC `-T cs_6_5` (NRC only in the oracle).
    Cs6_5,
}

impl TargetProfile {
    /// The exact compiler target string (`"lib_6_3"`, `"ps_5_1"`, …).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lib6_3 => "lib_6_3",
            Self::Cs6_0 => "cs_6_0",
            Self::Vs5_1 => "vs_5_1",
            Self::Ps5_1 => "ps_5_1",
            Self::Cs5_1 => "cs_5_1",
            Self::Cs6_5 => "cs_6_5",
        }
    }

    /// `true` for SM 6.x DXIL targets, `false` for SM 5.1 DXBC targets.
    #[must_use]
    pub const fn is_dxil(self) -> bool {
        matches!(self, Self::Lib6_3 | Self::Cs6_0 | Self::Cs6_5)
    }
}

/// How a shader artifact is produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompilePath {
    /// Build-time DXC (`crates/shaders/build.rs` → `dxc.exe -T lib_6_3 -O3 -HV 2018`), one
    /// artifact per define set. The runtime DXC loader remains as the diagnostic/live-tuning
    /// fallback (`PORTING-MANIFEST-rt.md` §6).
    BuildTimeDxc,
    /// Runtime DXC: `LoadLibraryExW(dxcompiler.dll)` + `DxcCreateInstance`
    /// (`dx12_rt_scene.cpp:334-505`, `nrc_gi.cpp:204-260`). Never linked.
    RuntimeDxc,
    /// Runtime `D3DCompile` (`d3dcompiler_47.dll`) producing DXBC
    /// (`dx12_device.cpp:3923-3939`) — path A/B/C of the support manifest.
    RuntimeD3DCompile,
    /// The source is pinned, embedded and hashed, but this build produces **no** artifact for it.
    /// Used for a pinned source whose compiler plan is not implemented yet; every current
    /// descriptor is `BuildTimeDxc` (NRC's seven `cs_6_5` entries were the last `SourceOnly`
    /// source and are now build-time artifacts, one per entry).
    SourceOnly,
    /// A checked-in DXIL blob with no committed generator (path E).
    EmbeddedDxil,
}

impl CompilePath {
    /// Short diagnostic label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BuildTimeDxc => "build-time-dxc",
            Self::RuntimeDxc => "runtime-dxc",
            Self::RuntimeD3DCompile => "d3dcompile",
            Self::SourceOnly => "source-only",
            Self::EmbeddedDxil => "embedded-dxil",
        }
    }

    /// `true` when the artifact is compiled at run time (DXC or D3DCompile).
    #[must_use]
    pub const fn is_runtime(self) -> bool {
        matches!(self, Self::RuntimeDxc | Self::RuntimeD3DCompile)
    }
}

/// How entry points are selected for one shader source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// One library compile; the names are exports of the DXIL container.
    Library,
    /// One compilation per name, selected by DXC `-E <name>` or the
    /// `D3DCompile` entry argument.
    PerEntry,
}

/// The entry points a shader artifact must contain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryPoint {
    /// Library exports vs one compile per name.
    pub kind: EntryKind,
    /// HLSL function names, in the order the oracle exports/compiles them.
    pub names: &'static [&'static str],
}

impl EntryPoint {
    /// `true` when `name` is one of the declared entry points.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.names.contains(&name)
    }
}

/// Relationship between an embedded source and its generated C++ header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderSync {
    /// No generated C++ header is recorded for this source.
    NotGenerated,
    /// The header's `source sha256` equals the hash of the embedded source.
    InSync,
    /// The header records a different hash: it was generated from older source.
    /// The C++ build keeps compiling the stale copy until the script is re-run.
    Stale {
        /// The SHA-256 recorded in the generated header.
        recorded: &'static str,
    },
}

/// One authored shader: source, contract and provenance.
#[derive(Clone, Copy, Debug)]
pub struct ShaderDesc {
    /// Stable identifier.
    pub id: ShaderId,
    /// Human-readable name for the manifest / status lines.
    pub display_name: &'static str,
    /// Repo-relative source path (the readable source of truth).
    pub source_path: &'static str,
    /// Exact source text embedded at compile time (`include_str!`).
    pub source: &'static str,
    /// Entry points the artifact must contain.
    pub entry: EntryPoint,
    /// Compiler target profile.
    pub target: TargetProfile,
    /// Which compiler produces the artifact.
    pub compile_path: CompilePath,
    /// Preprocessor defines that are part of the artifact key. The oracle
    /// passes these values at run time, so a build-time port must key its
    /// artifacts on the whole set (`PORTING-MANIFEST-rt.md` §6).
    pub defines: &'static [&'static str],
    /// Compile flags the oracle requests (DXC spelling).
    pub flags: &'static [&'static str],
    /// Generated C++ header that mirrored this source before the W7 cutover.
    ///
    /// Historical provenance only: the path exists at tag
    /// `cpp-reference-2026-12-13`, not in the working tree.
    pub cpp_header: Option<&'static str>,
    /// `source sha256` recorded in [`Self::cpp_header`] at the frozen tag.
    pub cpp_sha256: Option<&'static str>,
    /// SHA-256 of the generated header's **embedded source text**, when it differs from the
    /// recorded hash (a header whose recorded line and body disagree). `None` means the
    /// header has no independently pinned body or its body matches [`Self::cpp_sha256`].
    ///
    /// This is *not* the stale-source detector: a header generated from an older `.hlsl`
    /// still records the hash of that older text, so its body matches its recording while
    /// both differ from [`Self::source`]. That state is reported by [`HeaderSync::Stale`].
    pub cpp_body_sha256: Option<&'static str>,
    /// Generation script in the frozen C++ tree (historical provenance).
    pub generator: Option<&'static str>,
    /// Wave that owns the source/compile decision.
    pub wave: &'static str,
    /// Rust module that will consume the artifact.
    pub owner: &'static str,
    /// Oracle-only caveats worth keeping next to the data.
    pub notes: &'static str,
}

/// Why a shader is still in [`PENDING_SHADERS`].
///
/// The word "pending" hides two very different states, so every row names its own. Neither state
/// is lost work: an [`Self::AuthoredRewrite`] stage is already ported (the C++ literal is the
/// frozen oracle reference), and a [`Self::ReplaceOrDrop`] blob must never be ported at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingDisposition {
    /// The stage is **already implemented** by an authored Rust shader; this row keeps the C++
    /// literal as the pinned oracle reference so the mapping stays visible and a rewrite cannot
    /// silently drift from the text it replaces. There is no extraction work left.
    AuthoredRewrite {
        /// The authored catalog row that owns the behaviour.
        authored: ShaderId,
    },
    /// The oracle stage is **dropped**: the authored Rust shader supersedes it and the blob must
    /// not be ported (the C++ fallback is the degraded path the rewrite exists to remove).
    Dropped {
        /// The authored catalog row that supersedes the blob.
        superseded_by: ShaderId,
    },
    /// A checked-in DXIL blob with no committed generator. Replace it with a build-time artifact
    /// from authored HLSL, or delete it; never hand-edit the header. Not usable by the Rust tree.
    ReplaceOrDrop,
}

impl PendingDisposition {
    /// Short diagnostic label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AuthoredRewrite { .. } => "authored-rewrite",
            Self::Dropped { .. } => "dropped",
            Self::ReplaceOrDrop => "replace-or-drop",
        }
    }

    /// The authored row that owns (or supersedes) the stage, when there is one.
    #[must_use]
    pub const fn authored(self) -> Option<ShaderId> {
        match self {
            Self::AuthoredRewrite { authored } => Some(authored),
            Self::Dropped { superseded_by } => Some(superseded_by),
            Self::ReplaceOrDrop => None,
        }
    }
}

/// The immutable pin that makes a pending row's C++ text/blob content-addressed.
///
/// A pin is what a test re-derives from the frozen tree, so a pending row cannot rot into a stale
/// name: if the C++ text or blob bytes move, the test fails and names the row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingPin {
    /// SHA-256 of the exact C++ literal text (newline-normalised; several literals concatenated
    /// when the oracle compiles a prefix + body pair).
    CppText { sha256: &'static str },
    /// SHA-256 of the embedded DXIL blob's **decoded bytes**, plus its byte length. This is the
    /// binary identity a rebuild would have to reproduce, not a text hash.
    DxilBytes { sha256: &'static str, bytes: usize },
}

impl PendingPin {
    /// The pinned SHA-256 (64 lower-case hex).
    #[must_use]
    pub const fn sha256(self) -> &'static str {
        match self {
            Self::CppText { sha256 } | Self::DxilBytes { sha256, .. } => sha256,
        }
    }
}

/// One shader known to the oracle that has **no authored `.hlsl`** in this tree.
///
/// These are catalogued (name, path, C++ symbol, profile, disposition, content pin) so no stage
/// and no source text can be silently lost. Their text is deliberately not copied into Rust
/// unless the row is an [`PendingDisposition::AuthoredRewrite`], whose Rust implementation lives
/// in its own authored row; the C++ literal/blob stays the frozen oracle reference.
#[derive(Clone, Copy, Debug)]
pub struct PendingShader {
    /// Stable snake_case slug (`"blit_ps"`).
    pub slug: &'static str,
    /// Human-readable name.
    pub display_name: &'static str,
    /// Repo-relative file that currently holds the text or blob.
    pub source_of_truth: &'static str,
    /// C++ symbol (and line when useful) that defines the text/blob.
    pub definition: &'static str,
    /// Entry points the C++ compile requests.
    pub entry: EntryPoint,
    /// Compiler target profile.
    pub target: TargetProfile,
    /// How the C++ build produces the artifact today.
    pub compile_path: CompilePath,
    /// Whether this row is a permanent oracle reference, a dropped stage, or a replace-or-drop blob.
    pub disposition: PendingDisposition,
    /// The re-derivable content pin for the C++ text/blob.
    pub pin: PendingPin,
    /// The follow-up that retires this entry, or why it is permanent (see [`Self::disposition`]).
    pub follow_up: &'static str,
}

const MAIN_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::PerEntry,
    names: &["main"],
};

const SUN_CONE_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::Library,
    names: &["RayGen", "ClosestHit", "Miss"],
};

const RADIANCE_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::Library,
    names: &["RadianceRayGen", "ClosestHit", "Miss"],
};

const REFLECTION_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::Library,
    names: &["ReflectionRayGen", "ClosestHit", "Miss"],
};

const PATH_TRACE_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::Library,
    names: &["PathTraceRayGen", "ClosestHit", "Miss"],
};

const NRC_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::PerEntry,
    names: &[
        "NrcClearCounters",
        "NrcEmitGrid",
        "NrcTraceSamples",
        "NrcMetric",
        "NrcCopyPredictions",
        "NrcGiCalib",
        "NrcGiModulate",
    ],
};

const COMPUTE_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::PerEntry,
    names: &["CSMain"],
};

const DXIL_LIBRARY_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::Library,
    names: &["RayGen", "ClosestHit", "Miss"],
};

const DXIL_DEMO_ENTRY: EntryPoint = EntryPoint {
    kind: EntryKind::Library,
    names: &["RayGen", "ClosestHit", "AnyHit", "Miss"],
};

// Every authored source lives in this crate. W7 moved the three that used to be embedded
// straight out of `native/shaders/`; the moved bytes matched the frozen oracle's text. On
// 2026-12-20 the Rust shadow library was revised (the per-pixel diagnostic probe became a
// sparse lattice); `RtSunConeShadow`'s recorded source hash and the snapshot test were updated
// in the same commit. The frozen C++ text remains at `cpp-reference-2026-12-13`.
const RT_SUN_CONE_SHADOW_HLSL: &str = include_str!("../hlsl/rt_sun_cone_shadow.hlsl");
const RT_LIGHTING_HLSL: &str = include_str!("../hlsl/rt_lighting.hlsl");
const RT_REFLECTIONS_HLSL: &str = include_str!("../hlsl/rt_reflections.hlsl");
// NRC is W5-owned: the renderer keeps its own pinned copy of the frozen
// `native/shaders/nrc_gi.hlsl` at `cpp-reference-2026-12-13` (SHA-256 below) so the stale
// generated C++ header cannot become the Rust source of truth. `tests/catalog.rs` pins
// every recorded hash; the frozen files themselves are only available at the tag.
const NRC_GI_HLSL: &str = include_str!("../hlsl/nrc_gi.hlsl");
/// W5.6: the three Ray Regeneration compute passes extracted from
/// `native/src/fsr_ray_regeneration.cpp` (entry renamed `main` → `CSMain` for the build-time
/// compute path; every other byte is the frozen literal).
const RR_PREPARE_HLSL: &str = include_str!("../hlsl/rr_prepare.hlsl");
const RR_GBUFFER_PREPARE_HLSL: &str = include_str!("../hlsl/rr_gbuffer_prepare.hlsl");
const RR_GBUFFER_RESOLVE_HLSL: &str = include_str!("../hlsl/rr_gbuffer_resolve.hlsl");
/// The RT snapshots that used to live inside `redstone-rt`; W4.2 moved them here so every RT
/// library is catalogued, embedded and compiled by one build path.
const DXR_SMOKE_HLSL: &str = include_str!("../hlsl/dxr_smoke.hlsl");
const SUN_MASK_PROBE_HLSL: &str = include_str!("../hlsl/sun_mask_probe.hlsl");
const RT_GBUFFER_HLSL: &str = include_str!("../hlsl/rt_gbuffer.hlsl");
const HAND_DENOISE_SPATIAL_HLSL: &str = include_str!("../hlsl/rt_hand_denoise_spatial.hlsl");
const HAND_DENOISE_TEMPORAL_HLSL: &str = include_str!("../hlsl/rt_hand_denoise_temporal.hlsl");
/// W5.2: the shared capture motion-vector pass extracted from `ngx_dlss_render.cpp`'s
/// `kMvShader` literal. It lives under `hlsl/ffx/` because the `redstone-ffx` capture
/// module owns the consumer, but the catalog owns the source and the build-time artifact
/// (`PORTING-MANIFEST-ffx.md` §10).
const MV_CS_HLSL: &str = include_str!("../hlsl/ffx/mv_cs.hlsl");

// The present/HUD/custom-frame-generation family, extracted byte-for-byte from
// `native/src/dx12_blit_shaders.h` by the 2026-12-14 shader-followup. The oracle builds these
// with `D3DCompile` at lazy PSO init (`vs_5_1`/`ps_5_1`), so their catalog rows are
// `CompilePath::RuntimeD3DCompile` and deliberately have **no** build-time DXC spec: DXC has no
// SM 5.1 target, and re-targeting them to SM 6.0 would change the compiled bytes relative to the
// oracle. `tests/parity.rs` pins the text against the C++ literals and the absence of an artifact.
const BLIT_VS_HLSL: &str = include_str!("../hlsl/blit_vs.hlsl");
const BLIT_PS_HLSL: &str = include_str!("../hlsl/blit_ps.hlsl");
const BLIT_HUD_PS_HLSL: &str = include_str!("../hlsl/blit_hud_ps.hlsl");
const BLIT_SHARPEN_PS_HLSL: &str = include_str!("../hlsl/blit_sharpen_ps.hlsl");
const BLIT_HDR_PS_HLSL: &str = include_str!("../hlsl/blit_hdr_ps.hlsl");
const BLIT_HDR_SHARPEN_PS_HLSL: &str = include_str!("../hlsl/blit_hdr_sharpen_ps.hlsl");
const BLIT_HDR_HUD_PS_HLSL: &str = include_str!("../hlsl/blit_hdr_hud_ps.hlsl");
const FRAMEGEN_PS_HLSL: &str = include_str!("../hlsl/framegen_ps.hlsl");
const FRAMEGEN_HDR_PS_HLSL: &str = include_str!("../hlsl/framegen_hdr_ps.hlsl");
const RT_SURFACE_CLASS_HLSL: &str = include_str!("../hlsl/rt_surface_class.hlsl");
const RT_PATH_TRACE_HLSL: &str = include_str!("../hlsl/rt_path_trace.hlsl");

/// Every **authored** shader, embedded and hashed. Table order equals
/// [`ShaderId::ALL`].
pub static ALL_SHADERS: &[ShaderDesc] = &[
    ShaderDesc {
        id: ShaderId::RtSunConeShadow,
        display_name: "RT sun-cone shadow visibility mask",
        source_path: "renderer/crates/shaders/hlsl/rt_sun_cone_shadow.hlsl",
        source: RT_SUN_CONE_SHADOW_HLSL,
        entry: SUN_CONE_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[
            "RT_SUN_CONE_SAMPLES=<samples>",
            "RT_SUN_ANGLE_DEG=<degrees>",
            "RT_SUN_STATIC_PATTERN / RT_SUN_DYNAMIC_PATTERN (exactly one)",
        ],
        flags: &["-O3", "-HV 2018"],
        cpp_header: Some("native/src/rt_sun_cone_hlsl.h"),
        cpp_sha256: Some("8a6fc1069c4e639449233fbd0ce28e4cac288ba16c23939f60fd84d648e08b2a"),
        cpp_body_sha256: None,
        generator: Some("cpp-reference-2026-12-13: native/shaders/embed-hlsl.ps1"),
        wave: "W4",
        owner: "redstone-rt::rtpso / redstone-rt::sun_mask (W4.2/W4.3)",
        notes: "The only RT library with an embedded-DXIL fallback in C++ \
                (`rt_shadow_bytes.h`, hard point-sun shadows). The Rust port drops \
                the fallback (PORTING-MANIFEST-rt.md §5) and keeps this source. \
                `build.rs` ships the `spp=4 angle=0.2670deg dynamic` artifact; every \
                other define set compiles through the runtime DXC fallback.",
    },
    ShaderDesc {
        id: ShaderId::RtLighting,
        display_name: "RT radiance (RTGI) library",
        source_path: "renderer/crates/shaders/hlsl/rt_lighting.hlsl",
        source: RT_LIGHTING_HLSL,
        entry: RADIANCE_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[
            "RT_SUN_CONE_SAMPLES=<samples>",
            "RT_SUN_ANGLE_DEG=<degrees>",
            "RT_LIGHT_MAX=8",
            "RT_SKY_DEPTH_EPS=3e-4",
        ],
        flags: &["-O3", "-HV 2018"],
        cpp_header: Some("native/src/rt_lighting_hlsl.h"),
        cpp_sha256: Some("93a61e95f8a7fc56d397c99daab462bf5e7775e52fe44fed82bcfe9cf1677385"),
        cpp_body_sha256: None,
        generator: Some("cpp-reference-2026-12-13: native/shaders/embed-hlsl.ps1"),
        wave: "W4",
        owner: "redstone-rt::radiance (W4.4)",
        notes: "No embedded-DXIL fallback: a compile failure leaves the radiance pass \
                off and the legacy mask keeps rendering (dx12_rt_scene.cpp:2453-2456). \
                `build.rs` ships the `(spp=4, angle=0.2670deg, dynamic)` artifact with \
                `RT_LIGHT_MAX=8`/`RT_SKY_DEPTH_EPS=3e-4`; other define sets use the runtime \
                fallback. The 3e-4 sky epsilon is load-bearing (26.4 far-plane sky sits at \
                ~1.44e-4).",
    },
    ShaderDesc {
        id: ShaderId::RtReflections,
        display_name: "RT water reflections library",
        source_path: "renderer/crates/shaders/hlsl/rt_reflections.hlsl",
        source: RT_REFLECTIONS_HLSL,
        entry: REFLECTION_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018"],
        cpp_header: Some("native/src/rt_reflections_hlsl.h"),
        cpp_sha256: Some("a97c110555e21d9097f8ce5211581798f184cfd381076109a1835c65c1845496"),
        cpp_body_sha256: None,
        generator: Some("cpp-reference-2026-12-13: native/shaders/embed-hlsl.ps1"),
        wave: "W4",
        owner: "redstone-rt::reflections (W4.5)",
        notes: "Declares `WaterScene` (a TLAS) at t2 and `SceneColor` at t3; the \
                C++ comment at dx12_rt_scene.cpp:3210 says \"water mask\" and is \
                wrong — port descriptor names from this HLSL, not the comment. \
                `build.rs` ships the define-free artifact; the runtime fallback covers \
                a DXC-less build. The pass stays off without a compile.",
    },
    ShaderDesc {
        id: ShaderId::NrcGi,
        display_name: "NRC GI compute library (7 compute entries)",
        source_path: "renderer/crates/shaders/hlsl/nrc_gi.hlsl",
        source: NRC_GI_HLSL,
        entry: NRC_ENTRY,
        target: TargetProfile::Cs6_5,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018"],
        cpp_header: Some("native/src/nrc_gi_hlsl.h"),
        cpp_sha256: Some("eba62f2b96d166323b651b5c76447261216dd68d5bbb58091570edebd579cb5e"),
        // The header is internally consistent: its recorded hash equals the SHA-256 of the
        // exact C++ literal body it embeds (verified by `tests/parity.rs`). It is still
        // stale relative to the current `.hlsl`, which is a different text.
        cpp_body_sha256: None,
        generator: Some("cpp-reference-2026-12-13: native/shaders/embed-nrc.ps1"),
        wave: "W5",
        owner: "redstone-ffx::radiance_cache (W5)",
        notes: "W5-owned. The pinned copy is the frozen source at tag \
                cpp-reference-2026-12-13 (sha256 ba30a880…, 1303 lines). The generated C++ \
                header native/src/nrc_gi_hlsl.h is a SELF-CONSISTENT OLDER REVISION: it \
                records `source sha256 = eba62f2b…` and embeds a body that hashes to the \
                same eba62f2b… (1281 lines), but that body is 22 lines shorter than the \
                current `.hlsl`. It lacks the three 2026-12-11 sanitize/clamp blocks \
                (9-, 8- and 7-line replacements, of which the first two are the one-line \
                `pred = max(...)` forms). The old test parser dropped the three literal-\
                opener newlines and reported a3d64df8…/1278 lines; the corrected audit \
                (`SHADER-PARITY-AUDIT-2026-12-14.md`) pins the actual body. The ~311-line \
                figure in the W5 hand-off is not what this tree contains. BuildTimeDxc since \
                W5.7: the build \
                compiles one `-T cs_6_5 -E <entry>` artifact per entry (the oracle's \
                nrc_gi.cpp:268-311 plan), keyed by `BakedArtifact::entry`; the frame path looks \
                them up with `redstone_shaders::find_entry`.",
    },
    ShaderDesc {
        id: ShaderId::RrPrepare,
        display_name: "Ray Regeneration legacy prepare (compute)",
        source_path: "renderer/crates/shaders/hlsl/rr_prepare.hlsl",
        source: RR_PREPARE_HLSL,
        entry: COMPUTE_ENTRY,
        target: TargetProfile::Cs6_0,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018", "-E CSMain"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W5",
        owner: "redstone-ffx::rayregen (W5.6 live path)",
        notes: "Extracted verbatim from kPrepareShader (fsr_ray_regeneration.cpp:728-866); the \
                only change is `void main` -> `void CSMain` so the build-time cs_6_0 artifact \
                matches `-E CSMain`. Inputs: raw R32F depth + R16G16F MVs + RGBA16F visibility; \
                outputs linear depth, octa normals/roughness/material, UV+depth MVs, the noisy \
                signal (visibility or hit distance), and synthesised albedo. 60 root-constant \
                DWORDs, 3 SRV / 6 UAV.",
    },
    ShaderDesc {
        id: ShaderId::RrGbufferPrepare,
        display_name: "Ray Regeneration G-buffer prepare (compute)",
        source_path: "renderer/crates/shaders/hlsl/rr_gbuffer_prepare.hlsl",
        source: RR_GBUFFER_PREPARE_HLSL,
        entry: COMPUTE_ENTRY,
        target: TargetProfile::Cs6_0,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018", "-E CSMain"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W5",
        owner: "redstone-ffx::rayregen (W5.6 live path)",
        notes: "Authored rewrite of kGbPrepareShader (fsr_ray_regeneration.cpp:902-968), which \
                remains the pinned oracle reference. Reads the shared G-buffer \
                normals/albedo/visibility (or the RTGI radiance pair in radiance mode) and writes \
                direct-diffuse radiance RGBA16F. One artifact, two contracts behind the gPad.x \
                opt-in word (`DX12_RT_COMPOSITE=1`): default 0 keeps the oracle-aligned \
                albedo-modulated signal; 1 writes the UNMODULATED signal required by AMD's \
                DIRECT_DIFFUSE contract (denoising.md 5.1.1). 16 root-constant DWORDs; 8 SRV / \
                2 UAV. The UAV range starts at its own table, not the C++ `kGbUavBase=8` offset \
                that clobbered SRVs before the P2 fix.",
    },
    ShaderDesc {
        id: ShaderId::RrGbufferResolve,
        display_name: "Ray Regeneration radiance -> visibility resolve (compute)",
        source_path: "renderer/crates/shaders/hlsl/rr_gbuffer_resolve.hlsl",
        source: RR_GBUFFER_RESOLVE_HLSL,
        entry: COMPUTE_ENTRY,
        target: TargetProfile::Cs6_0,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018", "-E CSMain"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W5",
        owner: "redstone-ffx::rayregen (W5.6 live path)",
        notes: "Authored rewrite of kGbResolveShader (fsr_ray_regeneration.cpp:970-1054), which \
                remains the pinned oracle reference. Divides the denoised radiance by the \
                expected lit radiance rebuilt from the same guides, falls back to the raw mask \
                where the model is not invertible, and forces visibility 1 on the G-buffer \
                linear-depth 0 sky sentinel. gPad.x selects the contract: default 0 keeps the \
                oracle-aligned albedo-modulated model (`albedo*N.L*sun` / dot(albedo,reference)); \
                opt-in `DX12_RT_COMPOSITE=1` uses the albedo-free model (3*N.L*sun for the \
                replicated scalar, the channel sum of the reference in radiance mode). Same 8/2 \
                descriptor layout as the prepare.",
    },
    ShaderDesc {
        id: ShaderId::DxrSmoke,
        display_name: "DXR smoke-test library",
        source_path: "renderer/crates/shaders/hlsl/dxr_smoke.hlsl",
        source: DXR_SMOKE_HLSL,
        entry: DXIL_LIBRARY_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W4",
        owner: "redstone-rt::dxr (W4.0)",
        notes: "Moved out of `redstone-rt/src/dxr/smoke.hlsl` in W4.2 so the smoke test uses \
                the same build-time catalogue as the shipped mask. The runtime DXC loader is the \
                fallback when the build found no dxc.exe.",
    },
    ShaderDesc {
        id: ShaderId::SunMaskProbe,
        display_name: "Synthetic sun-mask probe library",
        source_path: "renderer/crates/shaders/hlsl/sun_mask_probe.hlsl",
        source: SUN_MASK_PROBE_HLSL,
        entry: DXIL_LIBRARY_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W4",
        owner: "redstone-rt::sun_mask::probe (W4.1 numeric self-test)",
        notes: "The W4.1 probe's kernel, moved here in W4.2. It is a test-only artifact: the \
                shipped dispatch uses the authored `rt_sun_cone_shadow` library.",
    },
    ShaderDesc {
        id: ShaderId::RtGbuffer,
        display_name: "RT G-buffer guide set (compute)",
        source_path: "renderer/crates/shaders/hlsl/rt_gbuffer.hlsl",
        source: RT_GBUFFER_HLSL,
        entry: COMPUTE_ENTRY,
        target: TargetProfile::Cs6_0,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018", "-E CSMain"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W4",
        owner: "redstone-rt::gbuffer (W4.7)",
        notes: "11 SRVs (t0..t10; t10 is the opt-in surface-class mask) / 6 UAVs with named \
                slots (the C++ merged-table UAV base 5 is the clobber hazard this port avoids), \
                60 DWORD root constants (InvVP/CurVP/CameraPos/Sun/Size/Flags/Material/PrevW/\
                Flags2), one slot per frame. Since 2026-12-14 the optional RT-composite opt-in \
                (`DX12_RT_COMPOSITE=1`, default off) selects AMD's normalized material id/3 \
                (water 2/3, foliage 1/3 from the LabPBR leaves flag, unknown 0); default-off \
                keeps the oracle's raw water id 2.0 and opaque 0.",
    },
    ShaderDesc {
        id: ShaderId::HandDenoiseSpatial,
        display_name: "Hand denoiser spatial cross-bilateral (compute)",
        source_path: "renderer/crates/shaders/hlsl/rt_hand_denoise_spatial.hlsl",
        source: HAND_DENOISE_SPATIAL_HLSL,
        entry: COMPUTE_ENTRY,
        target: TargetProfile::Cs6_0,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018", "-E CSMain"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W4",
        owner: "redstone-rt::hand_denoise (W4.8)",
        notes: "Pass A: 5x5 cross-bilateral guided by G-buffer normals or raw depth \
                (filter.w = 0 fallback).",
    },
    ShaderDesc {
        id: ShaderId::HandDenoiseTemporal,
        display_name: "Hand denoiser temporal reprojection (compute)",
        source_path: "renderer/crates/shaders/hlsl/rt_hand_denoise_temporal.hlsl",
        source: HAND_DENOISE_TEMPORAL_HLSL,
        entry: COMPUTE_ENTRY,
        target: TargetProfile::Cs6_0,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018", "-E CSMain"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W4",
        owner: "redstone-rt::hand_denoise (W4.8)",
        notes: "Pass B: motion reprojection + 3x3 TAA clamp; history parity/reset by \
                root constants. Both passes share one 7-descriptor table.",
    },
    ShaderDesc {
        id: ShaderId::MvCs,
        display_name: "Shared capture motion-vector + depth-copy (compute)",
        source_path: "renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl",
        source: MV_CS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Cs6_0,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018", "-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W5",
        owner: "redstone-ffx::capture (W5.2)",
        notes: "Ported from `ngx_dlss_render.cpp`'s `kMvShader` (the only depth/MV producer \
                in the C++ tree). Code lines are unchanged; two explanatory comments were \
                translated and the `uint2` typed-UAV warning comment was dropped. The C++ \
                oracle compiles `cs_5_1`; the catalog builds `cs_6_0 -E main` (the capture \
                pipeline consumes the DXIL directly, so no runtime `D3DCompile`). \
                `tests/parity.rs` pins the code-only equivalence to the frozen literal.",
    },
    // --- Path C: the present / HUD / HDR10 / CAS / custom frame-generation family ---
    // Extracted by the 2026-12-14 shader-followup (`SHADER-PARITY-AUDIT-2026-12-14.md` §4.5).
    // Every text below is the exact translation unit the oracle compiles; the six present bodies
    // are byte-identical to it, the vertex shader is the documented fullscreen-triangle port.
    ShaderDesc {
        id: ShaderId::BlitVs,
        display_name: "Fullscreen present vertex shader",
        source_path: "renderer/crates/shaders/hlsl/blit_vs.hlsl",
        source: BLIT_VS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Vs5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "redstone-native::blit (W3)",
        notes: "The oracle's `kBlitVS` (dx12_blit_shaders.h:15; also compiled as `framegen_vs`) \
                consumes a POSITION/TEXCOORD quad. This port draws a fullscreen triangle from \
                `SV_VertexID` instead (`DrawInstanced(3,1,0,0)`, no vertex buffer), the one \
                intentional text difference in the family; `tests/parity.rs` asserts it.",
    },
    ShaderDesc {
        id: ShaderId::BlitPs,
        display_name: "SDR bilinear present pixel shader",
        source_path: "renderer/crates/shaders/hlsl/blit_ps.hlsl",
        source: BLIT_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "redstone-native::blit (W3/W5.8)",
        notes: "Verbatim `kBlitPS` (dx12_blit_shaders.h:26). One SRV `t0` plus the root \
                signature's static LINEAR/CLAMP `s0`; the GPU ROPs convert the sampled float4 \
                into the back-buffer format, so a format-mismatched source still needs one draw.",
    },
    ShaderDesc {
        id: ShaderId::BlitHudPs,
        display_name: "SDR premultiplied-alpha HUD overlay pixel shader",
        source_path: "renderer/crates/shaders/hlsl/blit_hud_ps.hlsl",
        source: BLIT_HUD_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "redstone-native::blit (W3/W5.8)",
        notes: "Verbatim `kBlitHudPS` (dx12_blit_shaders.h:60); character-identical to `kBlitPS`, \
                and `tests/parity.rs` pins that. The premultiplied `(ONE, INV_SRC_ALPHA)` over \
                blend lives in the PSO, not the HLSL: the GUI target is already premultiplied, so \
                a second alpha multiply would darken text/icon edges.",
    },
    ShaderDesc {
        id: ShaderId::BlitSharpenPs,
        display_name: "SDR sharpened-upscale (CAS) pixel shader",
        source_path: "renderer/crates/shaders/hlsl/blit_sharpen_ps.hlsl",
        source: BLIT_SHARPEN_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "redstone-native::blit (W3/W5.8)",
        notes: "Verbatim `kBlitSharpenPS` (dx12_blit_shaders.h:36): a 5-tap unsharp mask in \
                **source-texel** units, ±0.15 ring clamp, saturated result. `b0` is \
                `{ sharpness, texelSize.xy, pad }`; the port binds the identical cbuffer as a root \
                CBV where the oracle used root constants (same layout, hazard-table preference).",
    },
    ShaderDesc {
        id: ShaderId::BlitHdrPs,
        display_name: "HDR10 (PQ/Rec.2020) blit pixel shader",
        source_path: "renderer/crates/shaders/hlsl/blit_hdr_ps.hlsl",
        source: BLIT_HDR_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "redstone-native::blit (W5.8)",
        notes: "`kHdrPrelude` + `kBlitHdrBody` (dx12_blit_shaders.h:81-122), i.e. exactly the \
                translation unit the oracle compiles: sRGB EOTF -> Rec.709/2020 -> x paper white \
                (`b1`) -> SMPTE ST 2084 PQ into R10G10B10A2. The prelude is inlined in each HDR \
                file so the embedded text is the compiled text; `tests/parity.rs` re-derives the \
                literal split. The golden SDR->HDR10 harness (native/tests/hdr_swapchain_harness.cpp) \
                compiled this same text.",
    },
    ShaderDesc {
        id: ShaderId::BlitHdrSharpenPs,
        display_name: "HDR10 (PQ/Rec.2020) sharpened-upscale pixel shader",
        source_path: "renderer/crates/shaders/hlsl/blit_hdr_sharpen_ps.hlsl",
        source: BLIT_HDR_SHARPEN_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "redstone-native::blit (W5.8)",
        notes: "`kHdrPrelude` + `kBlitHdrSharpenBody` (dx12_blit_shaders.h:81-143). The sharpen \
                runs in SDR-encoded space before the transfer function, exactly like the oracle; \
                sharpening PQ codes directly would shift mid-tones. Declares both `b0` and `b1`.",
    },
    ShaderDesc {
        id: ShaderId::BlitHdrHudPs,
        display_name: "HDR10 (PQ/Rec.2020) premultiplied-alpha HUD overlay pixel shader",
        source_path: "renderer/crates/shaders/hlsl/blit_hdr_hud_ps.hlsl",
        source: BLIT_HDR_HUD_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "redstone-native::blit (W5.8)",
        notes: "`kHdrPrelude` + `kBlitHdrHudBody` (dx12_blit_shaders.h:81-158). De-premultiplies \
                the GUI target's RGB, converts straight SDR to PQ at the paper white, then \
                re-premultiplies so the `(ONE, INV_SRC_ALPHA)` over-blend still composites \
                (opaque pixels exact; AA edges blend in PQ space, the documented approximation).",
    },
    ShaderDesc {
        id: ShaderId::FrameGenPs,
        display_name: "Custom linear-interpolation frame generation (SDR)",
        source_path: "renderer/crates/shaders/hlsl/framegen_ps.hlsl",
        source: FRAMEGEN_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "none yet (manifest-core C14, legacy CPU interpolator)",
        notes: "Verbatim `kFrameGenPS` (dx12_blit_shaders.h:168): a two-texture lerp of the \
                previous and current frame at the pushed `weight`, unrelated to AMD FSR FG. No \
                Rust consumer yet: the legacy interpolator is C14 and unscheduled. The text is \
                catalogued so the W7 `native/` deletion cannot lose it; `tests/parity.rs` pins it \
                and asserts no consumer claims it.",
    },
    ShaderDesc {
        id: ShaderId::FrameGenHdrPs,
        display_name: "Custom linear-interpolation frame generation (HDR10)",
        source_path: "renderer/crates/shaders/hlsl/framegen_hdr_ps.hlsl",
        source: FRAMEGEN_HDR_PS_HLSL,
        entry: MAIN_ENTRY,
        target: TargetProfile::Ps5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        defines: &[],
        flags: &["-E main"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W3",
        owner: "none yet (manifest-core C14, legacy CPU interpolator)",
        notes: "Verbatim `kFrameGenHdrPS` (dx12_blit_shaders.h:183): decodes both PQ inputs to \
                linear light, lerps there and re-encodes (a straight PQ-code lerp darkens \
                mid-tones). No Rust consumer yet (C14); catalogued so W7 keeps the text.",
    },
    ShaderDesc {
        id: ShaderId::RtSurfaceClass,
        display_name: "True surface-class mask (primary-coverage ray)",
        source_path: "renderer/crates/shaders/hlsl/rt_surface_class.hlsl",
        source: RT_SURFACE_CLASS_HLSL,
        entry: DXIL_LIBRARY_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "W4",
        owner: "redstone-rt::surface_class (W4.7 follow-up)",
        notes: "Rust-owned, no C++ source of truth. Replaces the G-buffer's `depth <= 3e-4` \
                no-surface rule (a 166.7-block reversed-Z cutoff) with a geometry test: one \
                primary ray for the ambiguous far band. Exports RayGen/ClosestHit/Miss so the \
                shared RTPSO/SBT builder owns it. `t0` depth, `t1` main TLAS, `t2` water TLAS, \
                `u0` R32F class (0 none / 1 opaque / 2 water).",
    },
    ShaderDesc {
        id: ShaderId::RtPathTrace,
        display_name: "Opt-in DXR path tracer (four RR signals)",
        source_path: "renderer/crates/shaders/hlsl/rt_path_trace.hlsl",
        source: RT_PATH_TRACE_HLSL,
        entry: PATH_TRACE_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::BuildTimeDxc,
        defines: &[],
        flags: &["-O3", "-HV 2018"],
        cpp_header: None,
        cpp_sha256: None,
        cpp_body_sha256: None,
        generator: None,
        wave: "RES-PATHTRACE",
        owner: "redstone-rt::path_trace (opt-in client path)",
        notes: "Rust-owned implementation, no C++ oracle. Opt-in client path since Stage A; when \
                rt_path_trace=1 it owns final lighting and feeds a four-signal RR context. \
                Traces the existing main + water TLASes, uses a block-grid geometric normal and a \
                per-instance proxy material table, and writes four RGBA16F signals for AMD RR \
                1.2.1: direct/indirect diffuse and direct/indirect specular. Water/glass primary \
                transport and block-albedo lookup are in; per-pixel texture/normal maps and TLAS \
                entities remain gaps. See docs/PATH-TRACE-STAGE-C-2026-12-14.md.",
    },
];

/// Every shader the oracle compiles/ships that has no authored `.hlsl` in this
/// tree, catalogued by path/symbol/disposition and content pin. Table order is
/// diagnostic order.
///
/// The 2026-12-14 shader-followup retired the nine blit/HUD/HDR/CAS/custom-FG rows: their text is
/// now embedded from `hlsl/blit*.hlsl` and `hlsl/framegen*.hlsl` in [`ALL_SHADERS`]. What remains
/// is deliberately not extractable:
///
/// * [`PendingDisposition::AuthoredRewrite`] — the stage is already a Rust rewrite; the C++ literal
///   stays the pinned oracle comparison (copying it would create a second source of truth);
/// * [`PendingDisposition::ReplaceOrDrop`] — checked-in DXIL blobs with no generator, to replace or
///   delete, never to port.
pub static PENDING_SHADERS: &[PendingShader] = &[
    // --- Path B/D: compute shaders embedded in C++ sources (authored rewrites) ---
    PendingShader {
        slug: "rt_gbuffer_cs",
        display_name: "G-buffer guide generation compute shader",
        source_of_truth: "native/src/rt_gbuffer.cpp",
        definition: "kGbufShader (rt_gbuffer.cpp:194), D3DCompile cs_5_1 at :556",
        entry: MAIN_ENTRY,
        target: TargetProfile::Cs5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        disposition: PendingDisposition::AuthoredRewrite {
            authored: ShaderId::RtGbuffer,
        },
        pin: PendingPin::CppText {
            sha256: "271b29b1eef41b36c7405e0a7416afbbb788da5c83adff03058185f2449247c6",
        },
        follow_up: "Permanent oracle reference, no extraction work left: the stage is the authored \
                    `RtGbuffer` rewrite (W4.7), which fixes the oracle's merged-table UAV base. \
                    Copying the literal would re-create the two-sources defect the catalog exists \
                    to prevent; `tests/parity.rs` pins both texts and proves they differ.",
    },
    PendingShader {
        slug: "rt_hand_denoise_spatial_cs",
        display_name: "Hand denoiser spatial cross-bilateral compute shader",
        source_of_truth: "native/src/rt_hand_denoise.cpp",
        definition: "kSpatialShader (rt_hand_denoise.cpp:224) + kCbuffer prefix (:497)",
        entry: MAIN_ENTRY,
        target: TargetProfile::Cs5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        disposition: PendingDisposition::AuthoredRewrite {
            authored: ShaderId::HandDenoiseSpatial,
        },
        pin: PendingPin::CppText {
            sha256: "01eef108a18d8df84080f429e157cd8ea3e9bac4f78ad423d2114d1b6bbea954",
        },
        follow_up: "Permanent oracle reference: the stage is the authored `HandDenoiseSpatial` \
                    rewrite (W4.8), which fixes the oracle's merged-table UAV base. The pin is the \
                    SHA-256 of `kCbuffer + kSpatialShader`; `tests/parity.rs` re-derives it and \
                    proves the authored text differs on purpose.",
    },
    PendingShader {
        slug: "rt_hand_denoise_temporal_cs",
        display_name: "Hand denoiser temporal reprojection compute shader",
        source_of_truth: "native/src/rt_hand_denoise.cpp",
        definition: "kTemporalShader (rt_hand_denoise.cpp:293) + kCbuffer prefix (:497)",
        entry: MAIN_ENTRY,
        target: TargetProfile::Cs5_1,
        compile_path: CompilePath::RuntimeD3DCompile,
        disposition: PendingDisposition::AuthoredRewrite {
            authored: ShaderId::HandDenoiseTemporal,
        },
        pin: PendingPin::CppText {
            sha256: "7f9ad7dada7f89955cd48c76e8327a99d75ae36d5fb4c0bd1dc5ccd93395762a",
        },
        follow_up: "Permanent oracle reference: the stage is the authored `HandDenoiseTemporal` \
                    rewrite (W4.8). The pin is the SHA-256 of `kCbuffer + kTemporalShader`; \
                    `tests/parity.rs` re-derives it and proves the authored text differs on purpose.",
    },
    // --- Path E: checked-in DXIL blobs (no generator committed) ---
    PendingShader {
        slug: "rt_shadow_fallback_lib",
        display_name: "Legacy hard-shadow DXIL fallback library",
        source_of_truth: "native/src/rt_shadow_bytes.h",
        definition: "g_rtShadowLib (rt_shadow_bytes.h:444)",
        entry: DXIL_LIBRARY_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::EmbeddedDxil,
        disposition: PendingDisposition::Dropped {
            superseded_by: ShaderId::RtSunConeShadow,
        },
        pin: PendingPin::DxilBytes {
            sha256: "9d938801238f9de7b72d8d5fc16ef3e14dcaf9c0b63a0618c02bf9435393153f",
            bytes: 8_640,
        },
        follow_up: "Drop, do not port (PORTING-MANIFEST-rt.md §5): hand-captured DXIL plus an \
                    `#if 0` FXC dump, no committed generator. The Rust mask compiles the authored \
                    `rt_sun_cone_shadow.hlsl` instead and skips the dispatch with a WARN on \
                    failure; the degraded hard-shadow fallback does not survive the rewrite. \
                    Delete the header with `native/`; never hand-edit it.",
    },
    PendingShader {
        slug: "dxr_smoke_lib",
        display_name: "DXR smoke-test DXIL library",
        source_of_truth: "native/src/dxr_shader_bytes.h",
        definition: "g_dxrSmokeLib (dxr_shader_bytes.h:141)",
        entry: DXIL_LIBRARY_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::EmbeddedDxil,
        disposition: PendingDisposition::ReplaceOrDrop,
        pin: PendingPin::DxilBytes {
            sha256: "67f8494e2a7fc2234d72b524a44851c07fdee091d6b66a8da969fe7031ada607",
            bytes: 5_188,
        },
        follow_up: "Replace or drop; never hand-edit. Diagnostic only \
                    (native/src/dx12_raytracing.cpp:299) and it has no committed generator: the \
                    bytes cannot be reproduced from this tree. The Rust smoke test compiles its own \
                    `dxr_smoke.hlsl` through the catalog, so this blob is not on any live path.",
    },
    PendingShader {
        slug: "dxr_demo_lib",
        display_name: "DXR demo DXIL library",
        source_of_truth: "native/src/dxr_demo_bytes.h",
        definition: "g_dxrDemoLib (dxr_demo_bytes.h:417)",
        entry: DXIL_DEMO_ENTRY,
        target: TargetProfile::Lib6_3,
        compile_path: CompilePath::EmbeddedDxil,
        disposition: PendingDisposition::ReplaceOrDrop,
        pin: PendingPin::DxilBytes {
            sha256: "5f30430787c1756ab7e3d170d043532f01f44ca2226fb3a0ce63f36ebd4352c6",
            bytes: 8_440,
        },
        follow_up: "Replace or drop; never hand-edit. Diagnostic only \
                    (native/src/dx12_raytracing.cpp:887) and has an `AnyHit` export with no \
                    committed generator. If a demo harness still needs it, compile it from \
                    authored HLSL in `dx12host`; otherwise delete it with `native/`.",
    },
];

/// Number of `lib_6_3` state objects the C++ oracle builds
/// (`dx12_rt_scene.cpp`: sun cone, radiance, reflections). NRC is `cs_6_5`, not
/// an RT library.
pub const CPP_RT_LIBRARY_COUNT: usize = 3;

/// The catalog row for `id`.
///
/// # Panics
///
/// Panics if `id` has no row in [`ALL_SHADERS`], which is a table bug the unit
/// tests catch (every [`ShaderId`] is present and the order matches).
#[must_use]
pub fn descriptor(id: ShaderId) -> &'static ShaderDesc {
    ALL_SHADERS
        .iter()
        .find(|shader| shader.id == id)
        .expect("redstone-shaders catalog is missing a ShaderId row")
}

/// Embedded HLSL source text of `id`.
#[must_use]
pub fn source(id: ShaderId) -> &'static str {
    descriptor(id).source
}

/// Compiler target profile of `id`.
#[must_use]
pub fn target(id: ShaderId) -> TargetProfile {
    descriptor(id).target
}

/// Entry points `id` must contain.
#[must_use]
pub fn entry(id: ShaderId) -> EntryPoint {
    descriptor(id).entry
}

/// How `id`'s artifact is produced.
#[must_use]
pub fn compile_path(id: ShaderId) -> CompilePath {
    descriptor(id).compile_path
}

/// Stable FNV-1a 64 content hash of `id`'s embedded source.
///
/// Computed over newline-normalised text so a CRLF checkout yields the same
/// hash (see [`crate::digest::normalize_newlines`]).
#[must_use]
pub fn hash(id: ShaderId) -> u64 {
    fnv1a64(normalize_newlines(source(id)).as_bytes())
}

/// SHA-256 (64 lower-case hex) of `id`'s embedded source, oracle-compatible.
#[must_use]
pub fn source_sha256(id: ShaderId) -> String {
    sha256_hex(normalize_newlines(source(id)).as_bytes())
}

/// Whether `id`'s generated C++ header still matches the embedded source.
#[must_use]
pub fn oracle_header_sync(id: ShaderId) -> HeaderSync {
    match descriptor(id).cpp_sha256 {
        None => HeaderSync::NotGenerated,
        Some(recorded) => {
            if recorded == source_sha256(id).as_str() {
                HeaderSync::InSync
            } else {
                HeaderSync::Stale { recorded }
            }
        }
    }
}

/// Number of C++-oracle `lib_6_3` RT libraries in [`ALL_SHADERS`].
///
/// This stays at [`CPP_RT_LIBRARY_COUNT`] (3) as the manifest's oracle-comparison gate. The two
/// renderer-owned snapshots ([`ShaderId::DxrSmoke`], [`ShaderId::SunMaskProbe`]) are RT libraries
/// too, but they have no C++ source of truth; count them via `ALL_SHADERS`/`baked_artifacts`.
#[must_use]
pub fn rt_library_count() -> usize {
    ALL_SHADERS
        .iter()
        .filter(|shader| shader.target == TargetProfile::Lib6_3 && shader.cpp_header.is_some())
        .count()
}

/// One-line provenance record for `id`, suitable for `dll-diag.log`.
///
/// The C++ RT init lines carry `sha256=<16 hex>`; this is the Rust equivalent
/// plus the catalog hash and the generated-header state.
#[must_use]
pub fn provenance_line(id: ShaderId) -> String {
    let shader = descriptor(id);
    let header = match oracle_header_sync(id) {
        HeaderSync::NotGenerated => "header=none".to_owned(),
        HeaderSync::InSync => "header=in-sync".to_owned(),
        HeaderSync::Stale { recorded } => format!("header=STALE(recorded={recorded})"),
    };
    format!(
        "redstone-shaders: id={} authored HLSL path={} bytes={} entries={} target={} compile={} sha256={} fnv1a64=0x{:016x} {header}",
        id.slug(),
        shader.source_path,
        shader.source.len(),
        shader.entry.names.join(","),
        shader.target.as_str(),
        shader.compile_path.as_str(),
        source_sha256(id),
        hash(id),
    )
}

fn header_state_label(sync: HeaderSync) -> &'static str {
    match sync {
        HeaderSync::NotGenerated => "n/a",
        HeaderSync::InSync => "in-sync",
        HeaderSync::Stale { .. } => "STALE",
    }
}

/// Compact entry list for the manifest table; `entry(id)` has the full list.
fn entries_summary(entry: EntryPoint) -> String {
    if entry.names.len() <= 3 {
        entry.names.join(",")
    } else {
        format!("{},+{} more", entry.names[0], entry.names.len() - 1)
    }
}

/// The C++ symbol part of a pending shader's `definition`.
fn definition_symbol(definition: &str) -> &str {
    definition.split(" (").next().unwrap_or(definition)
}

/// Multi-line, deterministic diagnostic manifest: every authored shader with
/// its contract and provenance, every pending shader with its source of truth,
/// and any generated-header divergence.
///
/// The tables are compact on purpose (one line per shader): full entry-point
/// lists, defines and TODOs are on the [`ShaderDesc`]/[`PendingShader`] records.
#[must_use]
pub fn manifest() -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(out, "redstone-shaders catalog v1");
    let _ = writeln!(
        out,
        "authored={} pending={} rt_libraries={} (C++ oracle builds {})",
        ALL_SHADERS.len(),
        PENDING_SHADERS.len(),
        rt_library_count(),
        CPP_RT_LIBRARY_COUNT
    );
    out.push('\n');
    out.push_str("AUTHORED (include_str!; renderer/crates/shaders/hlsl/*.hlsl)\n");
    let _ = writeln!(
        out,
        "{:<22} {:<8} {:<12} {:<32} {:<18} {:<16} header",
        "id", "target", "compile", "entries", "fnv1a64", "sha256[:16]"
    );
    for shader in ALL_SHADERS {
        let sha = source_sha256(shader.id);
        let _ = writeln!(
            out,
            "{:<22} {:<8} {:<12} {:<32} 0x{:016x} {} {}",
            shader.id.slug(),
            shader.target.as_str(),
            shader.compile_path.as_str(),
            entries_summary(shader.entry),
            hash(shader.id),
            &sha[..16],
            header_state_label(oracle_header_sync(shader.id))
        );
    }

    out.push('\n');
    out.push_str("PENDING (no authored .hlsl; disposition + pinned oracle reference)\n");
    let _ = writeln!(
        out,
        "{:<28} {:<8} {:<12} {:<26} {:<18} {:<36} symbol",
        "slug", "target", "compile", "entry", "disposition", "source-of-truth"
    );
    for shader in PENDING_SHADERS {
        let _ = writeln!(
            out,
            "{:<28} {:<8} {:<12} {:<26} {:<18} {:<36} {}",
            shader.slug,
            shader.target.as_str(),
            shader.compile_path.as_str(),
            entries_summary(shader.entry),
            shader.disposition.as_str(),
            shader.source_of_truth,
            definition_symbol(shader.definition)
        );
    }

    let stale: Vec<_> = ALL_SHADERS
        .iter()
        .filter(|shader| matches!(oracle_header_sync(shader.id), HeaderSync::Stale { .. }))
        .collect();
    if !stale.is_empty() {
        out.push('\n');
        out.push_str("NOTES\n");
        for shader in stale {
            if let HeaderSync::Stale { recorded } = oracle_header_sync(shader.id) {
                let _ = writeln!(
                    out,
                    "- {}: frozen header {} was STALE at the tag (recorded {}, source {}); provenance only, no C++ embed step remains ({})",
                    shader.id.slug(),
                    shader.cpp_header.unwrap_or("?"),
                    &recorded[..16],
                    &source_sha256(shader.id)[..16],
                    shader.generator.unwrap_or("the embed script"),
                );
            }
        }
    }
    let _ = writeln!(
        out,
        "\n{} pending shaders have no authored .hlsl; each records its C++ source of \
         truth + TODO in PENDING_SHADERS (renderer/docs/SHADERS.md).",
        PENDING_SHADERS.len()
    );

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn table_order_matches_shader_id_order() {
        assert_eq!(ALL_SHADERS.len(), ShaderId::ALL.len());
        for (shader, id) in ALL_SHADERS.iter().zip(ShaderId::ALL) {
            assert_eq!(shader.id, id, "ALL_SHADERS order must match ShaderId::ALL");
        }
    }

    #[test]
    fn every_authored_shader_has_non_empty_source() {
        for shader in ALL_SHADERS {
            assert!(
                !shader.source.is_empty(),
                "{} embedded an empty source",
                shader.id.slug()
            );
            assert!(
                shader.source.contains("void ") || shader.source.contains("main("),
                "{} does not look like HLSL (no function definition)",
                shader.id.slug()
            );
            // A 1 KiB floor guards the generated-header libraries against a truncated
            // extraction. Renderer-owned SM 5.1 present bodies are legitimately small (the SDR
            // bilinear body is 251 B), so their floor only catches an empty/one-line file.
            let floor = if shader.cpp_header.is_some() {
                1024
            } else {
                200
            };
            assert!(
                shader.source.len() > floor,
                "{} is suspiciously small ({} B, floor {floor})",
                shader.id.slug(),
                shader.source.len()
            );
            // include_str! must resolve to the source_path the catalog claims, and a
            // renderer-owned source must live under `renderer/crates/shaders/hlsl/`. NRC is the
            // deliberate exception: W5 pins its own copy so the stale C++ header is not the
            // Rust source of truth.
            let expected_path = if shader.id == ShaderId::NrcGi {
                "renderer/crates/shaders/hlsl/nrc_gi.hlsl".to_owned()
            } else if shader.id == ShaderId::MvCs {
                "renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl".to_owned()
            } else {
                format!("renderer/crates/shaders/hlsl/{}.hlsl", shader.id.slug())
            };
            assert_eq!(
                shader.source_path,
                expected_path,
                "{} source_path drifted from its slug",
                shader.id.slug()
            );
        }
    }

    #[test]
    fn expected_entries_and_profiles() {
        type Row = (
            ShaderId,
            TargetProfile,
            EntryKind,
            &'static [&'static str],
            CompilePath,
        );
        let expected: &[Row] = &[
            (
                ShaderId::RtSunConeShadow,
                TargetProfile::Lib6_3,
                EntryKind::Library,
                &["RayGen", "ClosestHit", "Miss"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::RtLighting,
                TargetProfile::Lib6_3,
                EntryKind::Library,
                &["RadianceRayGen", "ClosestHit", "Miss"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::RtReflections,
                TargetProfile::Lib6_3,
                EntryKind::Library,
                &["ReflectionRayGen", "ClosestHit", "Miss"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::NrcGi,
                TargetProfile::Cs6_5,
                EntryKind::PerEntry,
                &[
                    "NrcClearCounters",
                    "NrcEmitGrid",
                    "NrcTraceSamples",
                    "NrcMetric",
                    "NrcCopyPredictions",
                    "NrcGiCalib",
                    "NrcGiModulate",
                ],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::DxrSmoke,
                TargetProfile::Lib6_3,
                EntryKind::Library,
                &["RayGen", "ClosestHit", "Miss"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::RrPrepare,
                TargetProfile::Cs6_0,
                EntryKind::PerEntry,
                &["CSMain"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::RrGbufferPrepare,
                TargetProfile::Cs6_0,
                EntryKind::PerEntry,
                &["CSMain"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::RrGbufferResolve,
                TargetProfile::Cs6_0,
                EntryKind::PerEntry,
                &["CSMain"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::SunMaskProbe,
                TargetProfile::Lib6_3,
                EntryKind::Library,
                &["RayGen", "ClosestHit", "Miss"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::RtGbuffer,
                TargetProfile::Cs6_0,
                EntryKind::PerEntry,
                &["CSMain"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::HandDenoiseSpatial,
                TargetProfile::Cs6_0,
                EntryKind::PerEntry,
                &["CSMain"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::HandDenoiseTemporal,
                TargetProfile::Cs6_0,
                EntryKind::PerEntry,
                &["CSMain"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::MvCs,
                TargetProfile::Cs6_0,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::BuildTimeDxc,
            ),
            // The present/HUD/HDR/CAS/custom-frame-generation family: DXBC SM 5.1 through
            // `D3DCompile`, exactly like the oracle, so these are the only `RuntimeD3DCompile`
            // authored rows and they never produce a `BakedArtifact`.
            (
                ShaderId::BlitVs,
                TargetProfile::Vs5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::BlitPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::BlitHudPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::BlitSharpenPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::BlitHdrPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::BlitHdrSharpenPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::BlitHdrHudPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::FrameGenPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::FrameGenHdrPs,
                TargetProfile::Ps5_1,
                EntryKind::PerEntry,
                &["main"],
                CompilePath::RuntimeD3DCompile,
            ),
            (
                ShaderId::RtSurfaceClass,
                TargetProfile::Lib6_3,
                EntryKind::Library,
                &["RayGen", "ClosestHit", "Miss"],
                CompilePath::BuildTimeDxc,
            ),
            (
                ShaderId::RtPathTrace,
                TargetProfile::Lib6_3,
                EntryKind::Library,
                &["PathTraceRayGen", "ClosestHit", "Miss"],
                CompilePath::BuildTimeDxc,
            ),
        ];
        assert_eq!(expected.len(), ALL_SHADERS.len());
        for &(id, profile, kind, names, compile) in expected {
            assert_eq!(target(id), profile, "{} target", id.slug());
            assert_eq!(compile_path(id), compile, "{} compile path", id.slug());
            assert_eq!(entry(id).kind, kind, "{} entry kind", id.slug());
            assert_eq!(entry(id).names, names, "{} entries", id.slug());
        }
    }

    #[test]
    fn rt_library_set_matches_the_cpp_oracle() {
        let libraries: Vec<&str> = ALL_SHADERS
            .iter()
            .filter(|shader| shader.target == TargetProfile::Lib6_3 && shader.cpp_header.is_some())
            .map(|shader| shader.id.slug())
            .collect();
        assert_eq!(
            libraries,
            ["rt_sun_cone_shadow", "rt_lighting", "rt_reflections"]
        );
        assert_eq!(libraries.len(), CPP_RT_LIBRARY_COUNT);
        assert_eq!(rt_library_count(), CPP_RT_LIBRARY_COUNT);
    }

    #[test]
    fn catalog_has_no_duplicate_ids_or_paths() {
        let mut ids = HashSet::new();
        let mut paths = HashSet::new();
        for shader in ALL_SHADERS {
            assert!(ids.insert(shader.id), "duplicate id {}", shader.id.slug());
            assert!(
                paths.insert(shader.source_path),
                "duplicate source path {}",
                shader.source_path
            );
        }
        let mut slugs = HashSet::new();
        for shader in PENDING_SHADERS {
            assert!(
                slugs.insert(shader.slug),
                "duplicate pending slug {}",
                shader.slug
            );
            // An authored shader and a pending shader must not share a slug.
            assert!(
                !ids.iter().any(|id| id.slug() == shader.slug),
                "pending slug {} collides with an authored shader",
                shader.slug
            );
        }
    }

    #[test]
    fn pending_entries_are_complete() {
        assert_eq!(
            PENDING_SHADERS.len(),
            6,
            "expected 3 authored-rewrite oracle references and 3 embedded DXIL blobs; the \
             blit/framegen text is authored now"
        );
        for shader in PENDING_SHADERS {
            assert!(!shader.slug.is_empty());
            assert!(!shader.display_name.is_empty(), "{}", shader.slug);
            assert!(!shader.source_of_truth.is_empty(), "{}", shader.slug);
            assert!(
                shader.source_of_truth.starts_with("native/src/"),
                "{} source_of_truth should be a C++ path",
                shader.slug
            );
            assert!(!shader.definition.is_empty(), "{}", shader.slug);
            assert!(!shader.entry.names.is_empty(), "{}", shader.slug);
            assert!(!shader.follow_up.is_empty(), "{}", shader.slug);
            let pin = shader.pin.sha256();
            assert_eq!(pin.len(), 64, "{} pin length", shader.slug);
            assert!(
                pin.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "{} pin is not hex",
                shader.slug
            );
            // The pin kind must match how the oracle produces the artifact: a compiled literal is
            // text, a checked-in blob is bytes.
            match (shader.compile_path, shader.pin) {
                (CompilePath::RuntimeD3DCompile, PendingPin::CppText { .. }) => {}
                (
                    CompilePath::EmbeddedDxil,
                    PendingPin::DxilBytes {
                        bytes: blob_bytes, ..
                    },
                ) => assert!(blob_bytes > 0, "{} pins zero blob bytes", shader.slug),
                (path, pin) => panic!(
                    "{}: {:?} disposition has a {} pin",
                    shader.slug,
                    path,
                    match pin {
                        PendingPin::CppText { .. } => "text",
                        PendingPin::DxilBytes { .. } => "byte",
                    }
                ),
            }
            // Every referenced authored row must exist.
            if let Some(authored) = shader.disposition.authored() {
                assert!(
                    ALL_SHADERS.iter().any(|row| row.id == authored),
                    "{}: {} has no ALL_SHADERS row",
                    shader.slug,
                    authored.slug()
                );
            }
            match shader.disposition {
                PendingDisposition::AuthoredRewrite { authored } => {
                    assert_eq!(shader.compile_path, CompilePath::RuntimeD3DCompile);
                    assert_ne!(
                        target(authored),
                        shader.target,
                        "{}: the authored rewrite already compiles the oracle profile; the pending \
                         row would be redundant",
                        shader.slug
                    );
                }
                PendingDisposition::Dropped { superseded_by } => {
                    assert_eq!(shader.compile_path, CompilePath::EmbeddedDxil);
                    assert_eq!(
                        superseded_by,
                        ShaderId::RtSunConeShadow,
                        "{}: the authored mask supersedes the hard-shadow fallback",
                        shader.slug
                    );
                    assert_eq!(target(superseded_by), shader.target);
                }
                PendingDisposition::ReplaceOrDrop => {
                    assert_eq!(shader.compile_path, CompilePath::EmbeddedDxil);
                }
            }
            // A pending shader has no embedded text by definition.
            let embedded = ALL_SHADERS
                .iter()
                .any(|authored| authored.source_path == shader.source_of_truth);
            assert!(
                !embedded,
                "{} points at an embedded source; it belongs in ALL_SHADERS",
                shader.slug
            );
        }
        // The disposition split is exact, so a tolerated state cannot appear unnoticed.
        let mut rewrites = 0;
        let mut dropped = 0;
        let mut replace_or_drop = 0;
        for shader in PENDING_SHADERS {
            match shader.disposition {
                PendingDisposition::AuthoredRewrite { .. } => rewrites += 1,
                PendingDisposition::Dropped { .. } => dropped += 1,
                PendingDisposition::ReplaceOrDrop => replace_or_drop += 1,
            }
        }
        assert_eq!(
            (rewrites, dropped, replace_or_drop),
            (3, 1, 2),
            "3 authored rewrites, 1 dropped fallback, 2 replace-or-drop blobs"
        );
    }

    #[test]
    fn authored_sources_split_between_dxil_and_dxbc() {
        // The build plan is the `BuildTimeDxc` rows only. The present family is DXBC through
        // `D3DCompile` (DXC has no SM 5.1 target), so it must never appear in the artifact table.
        let dxbc: Vec<ShaderId> = ALL_SHADERS
            .iter()
            .filter(|shader| shader.compile_path == CompilePath::RuntimeD3DCompile)
            .map(|shader| shader.id)
            .collect();
        assert_eq!(
            dxbc,
            vec![
                ShaderId::BlitVs,
                ShaderId::BlitPs,
                ShaderId::BlitHudPs,
                ShaderId::BlitSharpenPs,
                ShaderId::BlitHdrPs,
                ShaderId::BlitHdrSharpenPs,
                ShaderId::BlitHdrHudPs,
                ShaderId::FrameGenPs,
                ShaderId::FrameGenHdrPs,
            ],
            "only the blit/framegen family is runtime D3DCompile"
        );
        for shader in ALL_SHADERS {
            match shader.compile_path {
                CompilePath::BuildTimeDxc | CompilePath::RuntimeDxc => {
                    assert!(shader.target.is_dxil(), "{}", shader.id.slug());
                }
                CompilePath::RuntimeD3DCompile => {
                    assert!(!shader.target.is_dxil(), "{}", shader.id.slug());
                }
                CompilePath::SourceOnly => panic!("{} is SourceOnly", shader.id.slug()),
                CompilePath::EmbeddedDxil => {
                    panic!(
                        "{} is an authored row with an embedded blob",
                        shader.id.slug()
                    )
                }
            }
        }
        // The frame-generation pair has no Rust consumer yet: C14 owns that stage. The text is
        // catalogued anyway so deleting `native/` cannot lose it.
        for id in [ShaderId::FrameGenPs, ShaderId::FrameGenHdrPs] {
            assert!(source(id).contains("FrameGenParams"), "{}", id.slug());
            assert!(descriptor(id).owner.contains("C14"), "{}", id.slug());
        }
    }

    #[test]
    fn defines_are_the_oracle_artifact_key() {
        let lighting = descriptor(ShaderId::RtLighting);
        assert!(lighting.defines.contains(&"RT_LIGHT_MAX=8"));
        assert!(lighting.defines.contains(&"RT_SKY_DEPTH_EPS=3e-4"));
        assert!(
            lighting
                .defines
                .iter()
                .any(|define| define.starts_with("RT_SUN_CONE_SAMPLES"))
        );
        assert!(
            lighting
                .defines
                .iter()
                .any(|define| define.starts_with("RT_SUN_ANGLE_DEG"))
        );
        let sun = descriptor(ShaderId::RtSunConeShadow);
        assert!(
            sun.defines
                .iter()
                .any(|define| define.contains("RT_SUN_STATIC_PATTERN")),
            "sun cone must record the pattern macro as part of its artifact key"
        );
        assert!(descriptor(ShaderId::NrcGi).defines.is_empty());
    }

    #[test]
    fn recorded_cpp_hashes_are_well_formed() {
        for shader in ALL_SHADERS {
            let Some(header) = shader.cpp_header else {
                // Renderer-owned sources (W4.2 snapshots) have no generated C++ header.
                assert!(shader.cpp_sha256.is_none());
                assert!(shader.cpp_body_sha256.is_none());
                assert!(shader.generator.is_none());
                continue;
            };
            let recorded = shader.cpp_sha256.expect("authored shader records a hash");
            assert!(header.starts_with("native/src/"), "{}", header);
            assert_eq!(recorded.len(), 64, "{} sha256 length", shader.id.slug());
            assert!(
                recorded.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "{} sha256 is not hex",
                shader.id.slug()
            );
            assert!(shader.generator.is_some(), "{}", shader.id.slug());
            if let Some(body) = shader.cpp_body_sha256 {
                assert_eq!(body.len(), 64, "{} body sha256 length", shader.id.slug());
                assert_ne!(
                    body,
                    recorded,
                    "{}: a body hash equal to the recorded hash is not a stale-header record",
                    shader.id.slug()
                );
            }
        }
    }

    #[test]
    fn rt_authored_sources_match_their_generated_headers() {
        // This is the stale-generated-header tripwire. If embed-hlsl.ps1 is re-run
        // after an HLSL edit, these stay green; if the HLSL is edited without
        // regenerating the header, the C++ oracle silently compiles old text and
        // this test names the shader.
        for id in [
            ShaderId::RtSunConeShadow,
            ShaderId::RtLighting,
            ShaderId::RtReflections,
        ] {
            assert_eq!(
                oracle_header_sync(id),
                HeaderSync::InSync,
                "{}: {} is stale; regenerate with {}",
                id.slug(),
                descriptor(id).cpp_header.unwrap_or("?"),
                descriptor(id).generator.unwrap_or("the embed script"),
            );
        }
        // NRC is W5-owned and its committed header is currently stale; the
        // catalog reports that instead of pretending it is in sync. If this
        // fails because embed-nrc.ps1 was re-run, update ShaderDesc::cpp_sha256
        // for NrcGi and change the expectation below to HeaderSync::InSync.
        assert_eq!(
            oracle_header_sync(ShaderId::NrcGi),
            HeaderSync::Stale {
                recorded: "eba62f2b96d166323b651b5c76447261216dd68d5bbb58091570edebd579cb5e"
            },
            "nrc_gi header state changed: see the comment above"
        );
    }

    #[test]
    fn hash_is_deterministic_and_ids_differ() {
        // `blit_ps` and `blit_hud_ps` are intentionally byte-identical (the oracle's `kBlitHudPS`
        // is character-for-character `kBlitPS`); every other pair must hash differently so a
        // catalog row cannot silently alias another shader.
        let mut hashes = HashSet::new();
        for id in ShaderId::ALL {
            if id == ShaderId::BlitHudPs {
                assert_eq!(hash(id), hash(ShaderId::BlitPs));
                continue;
            }
            assert_eq!(hash(id), hash(id));
            assert!(hashes.insert(hash(id)), "hash collision for {}", id.slug());
            assert_eq!(source_sha256(id), source_sha256(id));
        }
    }

    #[test]
    fn manifest_lists_every_shader_and_is_deterministic() {
        let first = manifest();
        assert_eq!(first, manifest());
        assert!(first.contains("authored=24"));
        assert!(first.contains("pending=6"));
        assert!(first.contains("rt_libraries=3"));
        for shader in ALL_SHADERS {
            assert!(
                first.contains(shader.id.slug()),
                "manifest omits {}",
                shader.id.slug()
            );
        }
        for shader in PENDING_SHADERS {
            assert!(
                first.contains(shader.slug),
                "manifest omits pending {}",
                shader.slug
            );
        }
        assert!(
            first.contains("STALE"),
            "manifest must surface the stale header"
        );
    }

    #[test]
    fn provenance_line_carries_hash_and_header_state() {
        let line = provenance_line(ShaderId::RtSunConeShadow);
        assert!(line.contains("id=rt_sun_cone_shadow"));
        assert!(line.contains("target=lib_6_3"));
        assert!(line.contains("compile=build-time-dxc"));
        assert!(line.contains("header=in-sync"));
        assert!(line.contains(&format!(
            "fnv1a64=0x{:016x}",
            hash(ShaderId::RtSunConeShadow)
        )));
        assert!(
            line.contains(
                "sha256=8a6fc1069c4e639449233fbd0ce28e4cac288ba16c23939f60fd84d648e08b2a"
            )
        );
    }
}
