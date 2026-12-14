//! Build-time DXC artifacts and their define-set keys (W4.2).
//!
//! [`crate::build.rs`](../build.rs) compiles every RT source at build time and emits
//! `$OUT_DIR/artifacts.rs`; this module turns that table into a typed lookup. The artifact key is
//! the define set, not the file name: the authored sun-cone library's visibility, loop unrolling
//! and pattern decorrelation all come from preprocessor defines, so an artifact compiled with a
//! different `RT_SUN_CONE_SAMPLES`/`RT_SUN_ANGLE_DEG`/pattern is a different shader.
//!
//! The shipped profile (`spp=4`, `angle=0.2670°`, dynamic pattern) is the one artifact the build
//! produces. Any other runtime configuration (live `rt_samples`/`rt_sun_angle` tuning, a config
//! file with another angle) misses this table and is compiled in-process by
//! `redstone_rt::dxc` — the retained diagnostic/live-tuning path. A build without `dxc.exe`
//! produces an empty table and every RT consumer uses that fallback.
//!
//! # Provenance
//!
//! Every artifact carries the compiler's `--version` line ([`BakedArtifact::dxc`]) and the catalog
//! keeps the source SHA-256 ([`crate::source_sha256`]); RT pipeline logs print both, so "which
//! shader revision was compiled by which compiler" is answerable without a debugger.

use crate::catalog::ShaderId;

mod generated {
    include!(concat!(env!("OUT_DIR"), "/artifacts.rs"));
}

/// The canonical define-set key of the authored sun-cone library.
///
/// The angle is stored as ten-thousandths of a degree because the oracle formats the define with
/// `%.4f` (`native/src/dx12_rt_scene.cpp:543`); the integer key makes the build-time lookup exact
/// where an `f32` comparison would be fragile. `new` clamps the sample count to `1..=8` (the
/// oracle's `rtSetSunCone` clamp) and canonicalises the angle the same way, so a runtime config
/// written as `0.267` matches the build-time `0.2670` artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SunConeDefines {
    samples: u32,
    angle_ten_thousandths: u32,
    static_pattern: bool,
}

impl SunConeDefines {
    /// Canonicalise `(samples, angle_deg, static)` into a define-set key.
    pub fn new(samples: u32, angle_deg: f32, static_pattern: bool) -> Self {
        let samples = samples.clamp(1, 8);
        let scaled = f64::from(angle_deg) * 10_000.0;
        let angle = if scaled.is_finite() && scaled > 0.0 {
            scaled.round().min(f64::from(u32::MAX)) as u32
        } else {
            0
        };
        Self {
            samples,
            angle_ten_thousandths: angle,
            static_pattern,
        }
    }

    /// A key from the already-canonical integers (used by the generated artifact table).
    pub const fn from_ten_thousandths(
        samples: u32,
        angle_ten_thousandths: u32,
        static_pattern: bool,
    ) -> Self {
        Self {
            samples,
            angle_ten_thousandths,
            static_pattern,
        }
    }

    /// Samples per pixel (`RT_SUN_CONE_SAMPLES`).
    pub const fn samples(self) -> u32 {
        self.samples
    }

    /// The cone half-angle in degrees.
    pub fn angle_deg(self) -> f32 {
        self.angle_ten_thousandths as f32 / 10_000.0
    }

    /// The angle in ten-thousandths of a degree (the canonical integer key).
    pub const fn angle_ten_thousandths(self) -> u32 {
        self.angle_ten_thousandths
    }

    /// Whether the per-frame pattern advance is compiled out (`RT_SUN_STATIC=1` equivalent).
    pub const fn static_pattern(self) -> bool {
        self.static_pattern
    }

    /// The exact `-D` arguments this key encodes, in the oracle's order.
    pub fn define_arguments(self) -> Vec<String> {
        vec![
            format!("-DRT_SUN_CONE_SAMPLES={}", self.samples),
            format!("-DRT_SUN_ANGLE_DEG={:.4}", self.angle_deg()),
            if self.static_pattern {
                "-DRT_SUN_STATIC_PATTERN=1".to_owned()
            } else {
                "-DRT_SUN_DYNAMIC_PATTERN=1".to_owned()
            },
        ]
    }
}

/// One build-time compiled artifact.
#[derive(Debug)]
pub struct BakedArtifact {
    /// Which catalog source it was compiled from.
    pub shader: ShaderId,
    /// The DXC `-E` entry-point name this artifact was compiled for.
    ///
    /// Per-entry compute sources (NRC's seven kernels) produce several artifacts for the same
    /// [`ShaderId`]; an empty string is a library compile (the DXIL exports are in the container).
    pub entry: &'static str,
    /// The define-set key, for shaders whose artifact depends on one.
    pub sun_cone: Option<SunConeDefines>,
    /// The DXC `-T <profile>` the artifact was compiled for (`"lib_6_3"`, `"cs_6_0"`, `"cs_6_5"`).
    ///
    /// Recorded so a test can prove the compiled profile matches [`ShaderDesc::target`] without
    /// trusting the build script's loop variable.
    ///
    /// [`ShaderDesc::target`]: crate::catalog::ShaderDesc::target
    pub target: &'static str,
    /// The exact `-D` arguments the artifact was compiled with (empty when define-free).
    ///
    /// This is the artifact key the oracle passes at run time; [`runtime_defines`] returns the
    /// same set for a live compile, so an artifact can prove it is the shipped profile.
    pub defines: &'static [&'static str],
    /// FNV-1a 64 over the newline-normalised source the compiler read.
    ///
    /// Equals [`crate::hash`] for the same [`ShaderId`]; a mismatch means the compiler read
    /// different text than the catalog embedded (a stale or redirected source path).
    pub source_fnv1a64: u64,
    /// The DXIL container (`DXBC` magic).
    pub bytes: &'static [u8],
    /// The compiler's `--version` line at build time.
    pub dxc: &'static str,
}

/// Every build-time artifact, in catalog order.
pub fn baked_artifacts() -> &'static [BakedArtifact] {
    generated::baked()
}

/// The compiler that produced the table (`""` when the build found no DXC).
pub fn baked_dxc() -> &'static str {
    generated::BAKED_DXC
}

/// How many sources were compiled at build time.
pub fn baked_count() -> usize {
    baked_artifacts().len()
}

/// Look up the artifact for `shader` compiled with `sun_cone` (pass `None` for define-free
/// libraries).
///
/// A per-entry source has several artifacts for the same shader; this returns the first, so
/// per-entry consumers must use [`find_entry`].
pub fn find(shader: ShaderId, sun_cone: Option<SunConeDefines>) -> Option<&'static BakedArtifact> {
    baked_artifacts().iter().find(|artifact| {
        artifact.shader == shader
            && match (artifact.sun_cone, sun_cone) {
                (None, None) => true,
                (Some(baked), Some(requested)) => baked == requested,
                _ => false,
            }
    })
}

/// Look up the artifact for `shader` compiled with `-E entry`
/// (e.g. `find_entry(ShaderId::NrcGi, "NrcEmitGrid")`).
pub fn find_entry(shader: ShaderId, entry: &str) -> Option<&'static BakedArtifact> {
    baked_artifacts()
        .iter()
        .find(|artifact| artifact.shader == shader && artifact.entry == entry)
}

/// The `-D` arguments a runtime compile must pass for `shader` to match its build-time artifact.
///
/// The sun-cone keys are shared by the mask and radiance libraries; radiance additionally bakes
/// `RT_LIGHT_MAX=8` and `RT_SKY_DEPTH_EPS=3e-4` (`PORTING-MANIFEST-rt.md` §2C, `build.rs`).
pub fn runtime_defines(shader: ShaderId, sun_cone: Option<SunConeDefines>) -> Vec<String> {
    let mut arguments = sun_cone
        .map(|key| key.define_arguments())
        .unwrap_or_default();
    if shader == ShaderId::RtLighting {
        arguments.push("-DRT_LIGHT_MAX=8".to_owned());
        arguments.push("-DRT_SKY_DEPTH_EPS=3e-4".to_owned());
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_define_key_canonicalises_the_oracle_formatting() {
        let key = SunConeDefines::new(4, 0.267, false);
        assert_eq!(key.angle_ten_thousandths(), 2_670);
        assert_eq!(key.angle_deg(), 0.267);
        assert_eq!(
            key.define_arguments(),
            [
                "-DRT_SUN_CONE_SAMPLES=4",
                "-DRT_SUN_ANGLE_DEG=0.2670",
                "-DRT_SUN_DYNAMIC_PATTERN=1",
            ]
        );
        assert_eq!(SunConeDefines::new(4, 0.267, false), key);
        assert_ne!(SunConeDefines::new(4, 0.2671, false), key);
    }

    #[test]
    fn the_key_clamps_the_sample_count_like_the_export() {
        assert_eq!(SunConeDefines::new(0, 0.267, false).samples(), 1);
        assert_eq!(SunConeDefines::new(99, 0.267, false).samples(), 8);
        assert_eq!(
            SunConeDefines::new(4, 0.267, true).define_arguments()[2],
            "-DRT_SUN_STATIC_PATTERN=1"
        );
    }

    #[test]
    fn a_build_without_dxc_reports_an_empty_artifact_table() {
        // This does not depend on the build-time tool: the point is the API is coherent in both
        // cases (a machine with DXC has the entries; one without has none and callers fall back).
        assert_eq!(baked_count(), baked_artifacts().len());
        if baked_dxc().is_empty() {
            assert!(baked_artifacts().is_empty());
        } else {
            assert!(!baked_dxc().is_empty());
        }
    }

    #[test]
    fn artifacts_record_the_catalog_profile_defines_and_source() {
        use crate::catalog::{CompilePath, EntryKind};

        for artifact in baked_artifacts() {
            assert_eq!(
                artifact.target,
                crate::target(artifact.shader).as_str(),
                "{}: artifact profile drifted from the catalog",
                artifact.shader.slug()
            );
            assert_eq!(
                artifact.source_fnv1a64,
                crate::hash(artifact.shader),
                "{}: the compiler read a different source than the catalog embeds",
                artifact.shader.slug()
            );
            let entry = crate::entry(artifact.shader);
            match entry.kind {
                EntryKind::Library => assert!(
                    artifact.entry.is_empty(),
                    "{}: a library artifact must not name an -E entry",
                    artifact.shader.slug()
                ),
                EntryKind::PerEntry => assert!(
                    entry.contains(artifact.entry),
                    "{}: {:?} is not a catalog entry",
                    artifact.shader.slug(),
                    artifact.entry
                ),
            }
            let expected_defines: Vec<String> = runtime_defines(artifact.shader, artifact.sun_cone);
            let actual_defines: Vec<String> = artifact
                .defines
                .iter()
                .map(|define| (*define).to_owned())
                .collect();
            assert_eq!(
                actual_defines,
                expected_defines,
                "{}: artifact defines drifted from runtime_defines",
                artifact.shader.slug()
            );
            assert!(
                artifact.bytes.starts_with(b"DXBC"),
                "{}: not a DXIL container",
                artifact.shader.slug()
            );
        }
        if baked_dxc().is_empty() {
            assert!(baked_artifacts().is_empty());
        } else {
            let build_time_sources = crate::ALL_SHADERS
                .iter()
                .filter(|shader| shader.compile_path == CompilePath::BuildTimeDxc)
                .count();
            assert_eq!(
                baked_artifacts().len(),
                build_time_sources + 6,
                "every build-time source contributes one artifact; NRC contributes seven"
            );
        }
    }
}
