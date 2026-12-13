//! W4.0 DXR smoke milestone: BLAS/TLAS → RTPSO → `DispatchRays` → GPU readback.
//!
//! This is the first **real** ray-tracing execution in the Rust rewrite. It owns the whole
//! hardware path the frozen oracle proved in `native/src/dx12_raytracing.cpp` (the
//! `[dx12] DXR smoke: …` line Java logs from `Dx12Device`'s constructor), but with the hazard
//! fixes the porting contract demands:
//!
//! ```text
//! 1. runtime DXC compile       HLSL -> DXIL (lib_6_3), no embedded DXIL fallback
//! 2. BLAS                      two triangles (one quad) in a DEFAULT-heap AS buffer
//! 3. TLAS                      one instance, identity transform, TRIANGLE_CULL_DISABLE
//! 4. RTPSO                     RayGen/ClosestHit/Miss + HitGroup, payload 8 B, depth 1
//! 5. SBT                       64-byte record stride (hazard 1161): starts at +0 / +64 / +128
//! 6. DispatchRays              64x64 rays through the real queue fence
//! 7. readback                  copy_buffer_to_buffer into a READBACK buffer, map, classify
//! ```
//!
//! # The scene and its exact known result
//!
//! One quad spans `y ∈ [-16, 0]` in the `z = 0` plane; every ray starts at `(0, 0, -1)` with
//! direction `(ndc.x, ndc.y, 1)` and therefore lands at `(ndc.x, ndc.y, 0)` with `t = 1`. The
//! 64×64 grid is split by the pixel-centre `ndc.y = 1 - (y + 0.5) / 32`:
//!
//! * rows `0..=31` have `ndc.y > 0` → **miss** (`2048`),
//! * rows `32..=63` have `ndc.y < 0` → **hit** (`2048`).
//!
//! No pixel centre lies on the silhouette, and the nearest edge is `1/64` away, so the result is
//! exact rather than statistical. A hit writes `instance | 0x01`, a miss `0xFF | 0x02`; the
//! instance byte proves the TLAS instance index reached the shader.
//!
//! # Ownership and state-cache rules
//!
//! * The smoke creates its **own** [`CommandContext`] and shader-visible descriptor heap: it never
//!   touches the session's `srv_heap`/`draw_heap`, so running it cannot evict a shipped profile's
//!   descriptors or invalidate its draw-state fast path.
//! * DXR-only recording (AS builds, `SetPipelineState1`, `DispatchRays`) runs inside
//!   [`ForeignDispatch`](redstone_gpu::cmd::ForeignDispatch) — the W2 guard that is the only
//!   public accessor for the open list and that invalidates the draw-state cache on drop. The
//!   guard is held for the whole raw block, so no W2 recording call can interleave with it.
//! * Buffer copies and the output buffer's `UNORDERED_ACCESS` transition stay on the W2
//!   [`CommandContext`], so the resource-state tracker owns them and the end-of-list `COMMON`
//!   restore happens exactly once.
//! * Acceleration-structure buffers are **not** tracked by W2 (there is no
//!   `ResourceUse::RaytracingAccelerationStructure` yet, see `renderer/docs/RT.md` §8), so their
//!   `COMMON -> RAYTRACING_ACCELERATION_STRUCTURE` barriers are recorded raw and they are
//!   deliberately never handed to the tracker.
//!
//! The reference contract, GPU evidence and the deferred scene work (RT scene upload, sun mask,
//! denoise) are in `renderer/docs/RT.md`.

#![deny(unsafe_code)]

use std::time::Instant;

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::Device;
use redstone_gpu::cmd::CommandError;
use redstone_gpu::contracts::ContractError;
use redstone_gpu::descriptor::DescriptorError;
use redstone_gpu::heap::HeapError;
use redstone_gpu::pipeline::PipelineError;
use redstone_gpu::resource::ResourceError;

pub mod dxc;
pub(crate) mod gpu;
pub mod rtpso;

pub use dxc::{DxcError, DxcLocation, DxcRuntime};
pub use rtpso::{SMOKE_SBT_STRIDE, SbtPlan};

/// The DXC target profile the smoke library is compiled for.
///
/// `lib_6_3` is the DXR 1.0 library profile and the exact profile the oracle compiles the sun
/// cone with (`native/src/dx12_rt_scene.cpp:559`). DXR 1.1 features (`lib_6_5`) are not used by
/// this milestone.
pub const TARGET_PROFILE: &str = "lib_6_3";

/// Dispatch width **and** height: the readback grid is `64 x 64 = 4096` u32 words (16 KiB).
pub const SMOKE_GRID: u32 = 64;

/// Bytes per output word in the readback buffer.
pub const OUTPUT_WORD_BYTES: u64 = 4;

/// Bytes of the `u0` output buffer (`SMOKE_GRID²` words).
pub const OUTPUT_BYTES: u64 = SMOKE_GRID as u64 * SMOKE_GRID as u64 * OUTPUT_WORD_BYTES;

/// `Payload.code` for a traced ray that reached `ClosestHit`.
pub const HIT_CODE: u32 = 1;

/// `Payload.code` for a traced ray that reached `Miss`.
pub const MISS_CODE: u32 = 2;

/// `Payload.code` written before `TraceRay` — must never survive a traced ray.
pub const NO_TRACE_CODE: u32 = 0;

/// Bit position of the instance byte inside one output word.
pub const INSTANCE_SHIFT: u32 = 8;

/// Mask of the instance byte inside one output word.
pub const INSTANCE_MASK: u32 = 0xFF;

/// The only instance id the smoke TLAS contains (`InstanceID = 0`).
pub const EXPECTED_INSTANCE_ID: u32 = 0;

/// Half extent of the smoke quad in world units (the quad covers `x ∈ [-16, 16]`, `y ∈ [-16, 0]`).
pub const QUAD_HALF_EXTENT: f32 = 16.0;

/// Triangles in the smoke BLAS (one quad = two triangles).
pub const BLAS_TRIANGLES: u32 = 2;

/// Instances in the smoke TLAS.
pub const TLAS_INSTANCES: u32 = 1;

/// The ray origin every smoke ray starts from.
pub const RAY_ORIGIN: [f32; 3] = [0.0, 0.0, -1.0];

/// `RayDesc::TMax`; the hit is at `t = 1`, so anything larger than 1 is a safe bound.
pub const RAY_T_MAX: f32 = 1000.0;

/// The smoke library's HLSL. W4.2 moved it into `redstone-shaders`; its build-time artifact
/// (`lib_6_3`, define-free) is preferred, with the runtime DXC compile as the fallback.
fn smoke_source() -> &'static str {
    redstone_shaders::source(redstone_shaders::ShaderId::DxrSmoke)
}

/// A failure of the DXR smoke path.
///
/// Every variant formats as a complete reason: the JNI export returns it verbatim behind the
/// `DXR smoke: FAIL ` prefix, so the Java log line and the `dll-diag.log` line are the same text.
#[derive(Debug, thiserror::Error)]
pub enum DxrError {
    /// The device does not expose DXR (`ID3D12Device5` missing or tier 0).
    #[error(
        "DXR unavailable on this device (raytracing tier {tier}, ID3D12Device5={device5}); \
         RDNA4 / DX12 Ultimate hardware is required"
    )]
    Unavailable {
        /// `D3D12_FEATURE_DATA_D3D12_OPTIONS5::RaytracingTier` (0, 10 = 1.0, 11 = 1.1).
        tier: i32,
        /// Whether `ID3D12Device5` could be queried.
        device5: bool,
    },

    /// DXC discovery or compilation failed.
    #[error(transparent)]
    Dxc(#[from] DxcError),

    /// A W2 buffer-descriptor/shader-table contract was violated.
    #[error(transparent)]
    Contract(#[from] ContractError),

    /// The W2 device layer failed.
    #[error(transparent)]
    Gpu(#[from] redstone_gpu::GpuError),

    /// A W2 resource could not be created.
    #[error(transparent)]
    Resource(#[from] ResourceError),

    /// A W2 descriptor could not be written.
    #[error(transparent)]
    Descriptor(#[from] DescriptorError),

    /// A W2 descriptor heap failed.
    #[error(transparent)]
    Heap(#[from] HeapError),

    /// A W2 command recording/submission call failed.
    #[error(transparent)]
    Command(#[from] CommandError),

    /// The W2 root-signature plan failed.
    #[error(transparent)]
    Pipeline(#[from] PipelineError),

    /// `CreateStateObject` rejected the RTPSO description.
    #[error("RTPSO CreateStateObject failed: HRESULT 0x{hr:08X}{detail}")]
    StateObject {
        /// HRESULT of the failed call.
        hr: u32,
        /// Optional detail (currently always empty; the runtime does not return one).
        detail: String,
    },

    /// `ID3D12StateObjectProperties::GetShaderIdentifier` returned null for an export.
    #[error("RTPSO export {export:?} has no shader identifier")]
    MissingShaderIdentifier {
        /// The export name whose identifier was null.
        export: &'static str,
    },

    /// The readback buffer did not contain `SMOKE_GRID²` words.
    #[error("DXR readback has {bytes} byte(s), expected {expected}")]
    ShortReadback {
        /// Bytes actually read from the mapping.
        bytes: usize,
        /// Bytes the grid requires.
        expected: usize,
    },

    /// A prebuild query returned a zero-sized acceleration structure.
    #[error("{what} prebuild info is zero (result={result} scratch={scratch})")]
    EmptyPrebuild {
        /// `"BLAS"` or `"TLAS"`.
        what: &'static str,
        /// `ResultDataMaxSizeInBytes`.
        result: u64,
        /// `ScratchDataSizeInBytes`.
        scratch: u64,
    },

    /// The sun-mask probe (or a dispatch) needs a built TLAS.
    #[error("no active TLAS to trace against (build the RT scene first)")]
    NoActiveTlas,

    /// The reflection pass needs a built water TLAS (layer-2 sections).
    #[error("no active water TLAS yet (no translucent water geometry built)")]
    NoWaterTlas,

    /// The sun-mask probe's compact readback needs a 256-byte row.
    #[error(
        "sun-mask probe grid {grid} is unsupported: an R32_FLOAT row of {grid} texels is \
         {row_bytes} B, but the single-copy readback path needs a 256-byte row (grid multiple of 64)"
    )]
    MaskGrid {
        /// Requested grid width/height.
        grid: u32,
        /// The row byte count that would result.
        row_bytes: u32,
    },

    /// The mask's global root signature failed to serialize.
    #[error("mask root signature serialization failed: HRESULT 0x{hr:08X}{detail}")]
    MaskRootSignature {
        /// HRESULT.
        hr: u32,
        /// Serializer error text.
        detail: String,
    },

    /// `CreateRootSignature` rejected the mask's serialized signature.
    #[error("mask CreateRootSignature failed: HRESULT 0x{hr:08X}")]
    MaskRootSignatureCreate {
        /// HRESULT.
        hr: u32,
    },

    /// A mask dispatch argument was missing or the wrong kind.
    #[error("mask dispatch rejected: {reason}")]
    MaskDispatch {
        /// What was wrong (names the argument).
        reason: String,
    },

    /// `rtMaskStats` was given a texture it cannot decode.
    #[error("mask stats rejected: {reason}")]
    MaskStats {
        /// What was wrong (format/dimensions/handle).
        reason: String,
    },

    /// A W4.7/W4.8 compute pipeline could not be created.
    #[error("compute pipeline rejected: {reason}")]
    ComputePipeline {
        /// What was wrong (shader/provenance/PSO description).
        reason: String,
    },

    /// A W4.7/W4.8 compute dispatch argument was missing or the wrong kind.
    #[error("compute dispatch rejected: {reason}")]
    ComputeDispatch {
        /// What was wrong (binding/size/state).
        reason: String,
    },
}

impl DxrError {
    /// The exact line the ABI export returns and logs.
    pub fn report_line(&self) -> String {
        format!("DXR smoke: FAIL {self}")
    }
}

/// The per-pixel probe points the report publishes (indexed in [`DxrSmokeReport::probes`]).
///
/// Two corners must miss and two must hit; the sample points are far from the silhouette at
/// `ndc.y = 0`, so a swap means the dispatch mapped rays to pixels differently than the CPU model.
pub const PROBE_PIXELS: [(u32, u32); 4] = [
    (0, 0),
    (SMOKE_GRID / 2, SMOKE_GRID / 2),
    (SMOKE_GRID - 1, 0),
    (SMOKE_GRID - 1, SMOKE_GRID - 1),
];

/// What one probed pixel read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeKind {
    /// `ClosestHit` ran (code 1).
    Hit,
    /// `Miss` ran (code 2).
    Miss,
    /// Neither ran (code 0) — a lost or partially executed dispatch.
    Untraced,
    /// An unknown code — the shader/CPU contract drifted.
    Unknown(u32),
}

impl ProbeKind {
    /// Lower-case evidence name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
            Self::Untraced => "untraced",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// One probe pixel and what it should have read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// Pixel x inside the dispatch grid.
    pub x: u32,
    /// Pixel y inside the dispatch grid.
    pub y: u32,
    /// What the readback contained.
    pub kind: ProbeKind,
    /// What [`ray_hits_scene`] says it must contain.
    pub expected: ProbeKind,
}

/// The classified readback of one dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanSummary {
    /// Pixels that reached `ClosestHit`.
    pub hits: u32,
    /// Pixels that reached `Miss`.
    pub misses: u32,
    /// Pixels that still carried [`NO_TRACE_CODE`].
    pub untraced: u32,
    /// Pixels with a code outside `{0, 1, 2}`.
    pub unknown: u32,
    /// The `InstanceIndex()` every hit reported (the contract is exactly one value, 0).
    pub hit_instances: Vec<u32>,
    /// The four probe points.
    pub probes: [Probe; 4],
}

impl ScanSummary {
    /// Whether the readback matches the analytic model exactly.
    pub fn matches_expected(&self) -> bool {
        let (hits, misses) = expected_counts();
        self.hits == hits
            && self.misses == misses
            && self.untraced == 0
            && self.unknown == 0
            && self.hit_instances.as_slice() == [EXPECTED_INSTANCE_ID]
            && self.probes.iter().all(|probe| probe.kind == probe.expected)
    }
}

/// A successful DXR smoke execution.
#[derive(Debug, Clone)]
pub struct DxrSmokeReport {
    /// Classified readback.
    pub scan: ScanSummary,
    /// Queue-fence value the smoke waited on.
    pub fence_value: u64,
    /// `dxcompiler.dll` path DXC was loaded from.
    pub dxc_path: String,
    /// DXC version string (`major.minor`, or `unknown`).
    pub dxc_version: String,
    /// DXIL byte count of the compiled library.
    pub dxil_bytes: usize,
    /// Bytes of the SBT upload image (three 64-byte records).
    pub sbt_bytes: u64,
    /// Wall-clock duration of the whole path (DXC load + compile + GPU + readback).
    pub elapsed_ms: f64,
}

impl DxrSmokeReport {
    /// The one-line, human-readable result the ABI export returns.
    ///
    /// Format contract (`renderer/docs/RT.md` §6): starts with `DXR smoke: hit=` and contains
    /// `miss=`, so a harness can grep pass/fail without parsing the rest.
    pub fn line(&self) -> String {
        let probes: Vec<&str> = self
            .scan
            .probes
            .iter()
            .map(|probe| probe.kind.name())
            .collect();
        let (expected_hits, expected_misses) = expected_counts();
        let verdict = if self.scan.matches_expected() {
            "PASS"
        } else {
            "MISMATCH"
        };
        format!(
            "DXR smoke: hit={} miss={} untraced={} unknown={} expected={}/{} probes=[{}] \
             event={} instance={} blasTris={} tlasInstances={} grid={}x{} payload={}B sbt={}B/{} \
             dxc=\"{}\" dxil={}B fence={} elapsed={:.1}ms",
            self.scan.hits,
            self.scan.misses,
            self.scan.untraced,
            self.scan.unknown,
            expected_hits,
            expected_misses,
            probes.join(","),
            verdict,
            self.scan.hit_instances.first().copied().unwrap_or(u32::MAX),
            BLAS_TRIANGLES,
            TLAS_INSTANCES,
            SMOKE_GRID,
            SMOKE_GRID,
            rtpso::PAYLOAD_BYTES,
            self.sbt_bytes,
            rtpso::RECORDS_PER_TABLE,
            self.dxc_version,
            self.dxil_bytes,
            self.fence_value,
            self.elapsed_ms,
        )
    }
}

/// Run the DXR smoke test on `device` (a real dispatch, no cached state).
///
/// Creates its own command context and descriptor heap; the caller owns the device and the GPU
/// lease. Every failure returns a typed [`DxrError`]; the JNI wrapper renders it through
/// [`DxrError::report_line`] so the Java log line and the diagnostic line agree.
pub fn run_smoke(device: &Device) -> Result<DxrSmokeReport, DxrError> {
    let result = run_smoke_inner(device);
    if let Err(error) = &result {
        // The failure line reaches `dll-diag.log` from every caller (the JNI wrapper, the GPU
        // probe, a future dx12host subcommand), not only from the ABI path.
        counter!("rt.dxr.smoke.fail").inc();
        evidence(error.report_line());
    }
    result
}

/// The fallible body of [`run_smoke`].
fn run_smoke_inner(device: &Device) -> Result<DxrSmokeReport, DxrError> {
    let started = Instant::now();
    let caps = device.caps();
    if !caps.device5 || caps.raytracing_tier < 10 || device.device5().is_none() {
        return Err(DxrError::Unavailable {
            tier: caps.raytracing_tier,
            device5: caps.device5,
        });
    }
    evidence(format!(
        "[dx12-rt] DXR smoke start: adapter=\"{}\" tier={} grid={}x{}",
        device.adapter_info().name,
        caps.raytracing_tier,
        SMOKE_GRID,
        SMOKE_GRID
    ));

    let source = smoke_source();
    let (dxil, dxc_path, dxc_version) =
        match redstone_shaders::find_artifact(redstone_shaders::ShaderId::DxrSmoke, None) {
            Some(artifact) => (
                artifact.bytes.to_vec(),
                "build-time artifact".to_owned(),
                artifact.dxc.to_owned(),
            ),
            None => {
                let dxc = DxcRuntime::discover()?;
                let library = dxc.compile(source, TARGET_PROFILE)?;
                (
                    library.dxil.clone(),
                    dxc.location().display().to_string(),
                    dxc.version_text(),
                )
            }
        };
    evidence(format!(
        "[dx12-rt] DXR smoke shader: dxc={} path=\"{}\" target={} source=sha256:{} hlsl={}B dxil={}B",
        dxc_version,
        dxc_path,
        TARGET_PROFILE,
        &redstone_shaders::source_sha256(redstone_shaders::ShaderId::DxrSmoke)[..16],
        source.len(),
        dxil.len()
    ));

    let outcome = gpu::execute(device, &dxil)?;
    let scan = classify(&outcome.words);

    let report = DxrSmokeReport {
        scan,
        fence_value: outcome.fence_value,
        dxc_path,
        dxc_version,
        dxil_bytes: dxil.len(),
        sbt_bytes: rtpso::SBT_BYTES,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    if report.scan.matches_expected() {
        counter!("rt.dxr.smoke.ok").inc();
        evidence(report.line());
    } else {
        counter!("rt.dxr.smoke.mismatch").inc();
        diag!(
            Level::Error,
            "[dx12-rt] DXR smoke readback does not match the analytic model: {}",
            report.line()
        );
    }
    Ok(report)
}

/// The `ndc` coordinate of one dispatch pixel, exactly as the raygeneration shader computes it.
///
/// Reproducing the shader's expression order matters: the CPU model is the oracle for the GPU
/// result, so it must not "clean up" the arithmetic.
pub fn ndc(x: u32, y: u32) -> (f32, f32) {
    let width = SMOKE_GRID as f32;
    let height = SMOKE_GRID as f32;
    let ndc_x = (x as f32 + 0.5) / width * 2.0 - 1.0;
    let ndc_y = 1.0 - (y as f32 + 0.5) / height * 2.0;
    (ndc_x, ndc_y)
}

/// Whether a primary ray for pixel `(x, y)` reaches the smoke quad.
///
/// The ray starts at [`RAY_ORIGIN`] with direction `(ndc.x, ndc.y, 1)`, so it crosses `z = 0` at
/// `t = 1` in `(ndc.x, ndc.y)`. The quad covers `x ∈ [-16, 16]` and `y ∈ [-16, 0]`.
pub fn ray_hits_scene(x: u32, y: u32) -> bool {
    let (ndc_x, ndc_y) = ndc(x, y);
    ndc_y < 0.0 && ndc_x.abs() <= QUAD_HALF_EXTENT && ndc_y >= -QUAD_HALF_EXTENT
}

/// The exact hit/miss pixel counts the analytic model predicts.
pub fn expected_counts() -> (u32, u32) {
    let mut hits = 0;
    let mut misses = 0;
    for y in 0..SMOKE_GRID {
        for x in 0..SMOKE_GRID {
            if ray_hits_scene(x, y) {
                hits += 1;
            } else {
                misses += 1;
            }
        }
    }
    (hits, misses)
}

/// Pack a shader payload into the output word: `code | instance << 8`.
pub const fn encode_result(code: u32, instance: u32) -> u32 {
    code | ((instance & INSTANCE_MASK) << INSTANCE_SHIFT)
}

/// Unpack an output word into `(code, instance)`.
pub const fn decode_result(word: u32) -> (u32, u32) {
    (
        word & INSTANCE_MASK,
        (word >> INSTANCE_SHIFT) & INSTANCE_MASK,
    )
}

/// Classify one output word.
pub const fn classify_word(word: u32) -> (ProbeKind, u32) {
    let (code, instance) = decode_result(word);
    let kind = match code {
        0 => ProbeKind::Untraced,
        1 => ProbeKind::Hit,
        2 => ProbeKind::Miss,
        other => ProbeKind::Unknown(other),
    };
    (kind, instance)
}

/// Classify a full readback into [`ScanSummary`].
pub fn classify(words: &[u32]) -> ScanSummary {
    let mut summary = ScanSummary {
        hits: 0,
        misses: 0,
        untraced: 0,
        unknown: 0,
        hit_instances: Vec::new(),
        probes: [Probe {
            x: 0,
            y: 0,
            kind: ProbeKind::Untraced,
            expected: ProbeKind::Untraced,
        }; 4],
    };
    for (index, word) in words.iter().copied().enumerate() {
        let (kind, instance) = classify_word(word);
        match kind {
            ProbeKind::Hit => {
                summary.hits += 1;
                if !summary.hit_instances.contains(&instance) {
                    summary.hit_instances.push(instance);
                }
            }
            ProbeKind::Miss => summary.misses += 1,
            ProbeKind::Untraced => summary.untraced += 1,
            ProbeKind::Unknown(_) => summary.unknown += 1,
        }
        // The grid is SMOKE_GRID² words; the probe index is derived from `(x, y)` so a wrong
        // dispatch order (row-major assumed) is visible instead of silently tolerated.
        let x = index as u32 % SMOKE_GRID;
        let y = index as u32 / SMOKE_GRID;
        if y < SMOKE_GRID {
            for (probe_index, (px, py)) in PROBE_PIXELS.iter().copied().enumerate() {
                if px == x && py == y {
                    summary.probes[probe_index] = Probe {
                        x,
                        y,
                        kind,
                        expected: if ray_hits_scene(x, y) {
                            ProbeKind::Hit
                        } else {
                            ProbeKind::Miss
                        },
                    };
                }
            }
        }
    }
    summary.hit_instances.sort_unstable();
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_analytic_model_is_half_hits_and_half_misses() {
        let (hits, misses) = expected_counts();
        assert_eq!(hits, 2048);
        assert_eq!(misses, 2048);
        assert_eq!(hits + misses, SMOKE_GRID * SMOKE_GRID);
    }

    #[test]
    fn the_pixel_split_follows_the_ndc_sign_and_never_touches_zero() {
        for y in 0..SMOKE_GRID {
            let (_, ndc_y) = ndc(0, y);
            assert_ne!(ndc_y, 0.0, "pixel row {y} lies on the silhouette");
            assert_eq!(ray_hits_scene(0, y), ndc_y < 0.0, "row {y}");
        }
        // Rows 0..=31 are the misses, rows 32..=63 the hits.
        assert!(!ray_hits_scene(0, 31));
        assert!(ray_hits_scene(0, 32));
    }

    #[test]
    fn the_quad_is_wide_enough_for_every_ray_column() {
        // The analytic model ignores `|ndc_x| <= QUAD_HALF_EXTENT` for the grid because the
        // quad spans 16 world units while rays only reach |x| <= 1; keep that true.
        for x in 0..SMOKE_GRID {
            let (ndc_x, _) = ndc(x, 32);
            assert!(ndc_x.abs() < QUAD_HALF_EXTENT, "column {x} leaves the quad");
            assert!(ndc_x.abs() <= 1.0, "column {x} leaves the NDC square");
        }
    }

    #[test]
    fn the_quad_geometry_covers_the_expected_region() {
        let vertices = rtpso::quad_vertices();
        assert_eq!(vertices.len(), BLAS_TRIANGLES as usize * 3);
        for vertex in vertices {
            assert_eq!(vertex[2], 0.0, "the quad must lie in the z = 0 plane");
            assert!(vertex[0].abs() <= QUAD_HALF_EXTENT);
            assert!((-QUAD_HALF_EXTENT..=0.0).contains(&vertex[1]));
        }
    }

    #[test]
    fn payload_words_round_trip_and_classify() {
        let hit = encode_result(HIT_CODE, EXPECTED_INSTANCE_ID);
        let miss = encode_result(MISS_CODE, 0xFFFF_FFFF);
        assert_eq!(hit, 0x0001);
        assert_eq!(miss, 0xFF02);
        assert_eq!(decode_result(hit), (HIT_CODE, EXPECTED_INSTANCE_ID));
        assert_eq!(decode_result(miss), (MISS_CODE, 0xFF));
        assert_eq!(classify_word(hit).0, ProbeKind::Hit);
        assert_eq!(classify_word(miss).0, ProbeKind::Miss);
        assert_eq!(classify_word(0).0, ProbeKind::Untraced);
        assert_eq!(classify_word(7).0, ProbeKind::Unknown(7));
    }

    fn perfect_readback() -> Vec<u32> {
        let mut words = vec![0u32; (SMOKE_GRID * SMOKE_GRID) as usize];
        for y in 0..SMOKE_GRID {
            for x in 0..SMOKE_GRID {
                words[(y * SMOKE_GRID + x) as usize] = if ray_hits_scene(x, y) {
                    encode_result(HIT_CODE, EXPECTED_INSTANCE_ID)
                } else {
                    encode_result(MISS_CODE, 0xFFFF_FFFF)
                };
            }
        }
        words
    }

    #[test]
    fn a_perfect_readback_matches_and_every_probe_is_expected() {
        let summary = classify(&perfect_readback());
        assert_eq!(summary.hits, 2048);
        assert_eq!(summary.misses, 2048);
        assert_eq!(summary.untraced, 0);
        assert_eq!(summary.unknown, 0);
        assert_eq!(summary.hit_instances, vec![EXPECTED_INSTANCE_ID]);
        assert!(summary.matches_expected());
        assert_eq!(
            summary.probes.map(|probe| probe.kind.name()),
            ["miss", "hit", "miss", "hit"]
        );
    }

    #[test]
    fn an_untraced_pixel_is_a_mismatch_not_a_pass() {
        let mut words = perfect_readback();
        words[0] = 0;
        let summary = classify(&words);
        assert_eq!(summary.untraced, 1);
        assert!(!summary.matches_expected());
    }

    #[test]
    fn the_shader_source_declares_the_contract_the_root_signature_binds() {
        // Reading the source is a CPU test on purpose: it fails when the HLSL and the root plan
        // drift apart, which is the descriptor-identity bug class (`AGENTS.md` §6).
        assert!(smoke_source().contains("register(t0)"), "TLAS must be t0");
        assert!(smoke_source().contains("register(u0)"), "output must be u0");
        assert!(smoke_source().contains("[shader(\"raygeneration\")]"));
        assert!(smoke_source().contains("[shader(\"closesthit\")]"));
        assert!(smoke_source().contains("[shader(\"miss\")]"));
        assert!(smoke_source().contains("void RayGen("));
        assert!(smoke_source().contains("void ClosestHit("));
        assert!(smoke_source().contains("void Miss("));
        assert!(smoke_source().contains("TraceRay("));
        // The two constants the CPU model reproduces must appear verbatim.
        assert!(smoke_source().contains("float3(0.0f, 0.0f, -1.0f)"));
        assert!(smoke_source().contains("float3(ndc.x, ndc.y, 1.0f)"));
    }

    #[test]
    fn the_target_profile_is_lib_6_3() {
        assert_eq!(TARGET_PROFILE, "lib_6_3");
    }

    #[test]
    fn every_failure_line_starts_with_the_documented_prefix() {
        let error = DxrError::Unavailable {
            tier: 0,
            device5: false,
        };
        assert!(error.report_line().starts_with("DXR smoke: FAIL "));
        let error = DxrError::ShortReadback {
            bytes: 0,
            expected: OUTPUT_BYTES as usize,
        };
        assert!(error.report_line().starts_with("DXR smoke: FAIL "));
        assert!(error.report_line().contains("16384"));
    }

    #[test]
    #[ignore = "requires dxcompiler.dll on this machine; creates no D3D12 device"]
    fn dxc_compiles_the_smoke_library_to_a_dxil_container() {
        // The CPU half of the GPU probe: proves discovery, the runtime load and the `lib_6_3`
        // compile without touching the GPU. Run with:
        //   cargo test -p redstone-rt -- --ignored --nocapture dxc_compiles_the_smoke_library
        let dxc = DxcRuntime::discover().expect("dxcompiler.dll discovery");
        let library = dxc
            .compile(smoke_source(), TARGET_PROFILE)
            .expect("lib_6_3 compile");
        assert_eq!(&library.dxil[..4], b"DXBC");
        assert!(library.dxil.len() > 64, "suspiciously small DXIL container");
        println!(
            "dxc: {} at {} (origin {:?})",
            dxc.version_text(),
            dxc.location().display(),
            dxc.location().origin()
        );
        println!(
            "dxil: {} bytes (hlsl {} bytes)",
            library.dxil.len(),
            smoke_source().len()
        );
    }
}
