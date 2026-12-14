//! Build-time DXC compilation of the ray-tracing shader artifacts (W4.2).
//!
//! `PORTING-MANIFEST-rt.md` §6 chose **build-time** DXC (`lib_6_3`, one artifact per define set)
//! over the oracle's runtime `dxcompiler.dll` search. This script finds the machine's `dxc.exe`,
//! compiles each catalogued RT source (the three ported RT libraries plus the two Rust-side
//! snapshots that used to live in `redstone-rt`), and emits
//! `$OUT_DIR/artifacts.rs` with `include_bytes!` references and the compiler's version string.
//!
//! # Define-set keys
//!
//! The authored sun-cone library is compiled for the **shipped profile**
//! (`RT_SUN_CONE_SAMPLES=4`, `RT_SUN_ANGLE_DEG=0.2670`, dynamic pattern). Any other runtime
//! configuration falls back to the in-process `dxcompiler.dll` compile
//! (`redstone_rt::dxc`), which is retained as the diagnostic/live-tuning path. The artifact key is
//! the canonical `(samples, angle_ten_thousandths, static_pattern)` triple in
//! `redstone_shaders::artifacts::SunConeDefines`, and the key recorded here must be produced by
//! the same canonicalisation the runtime uses (`new` below is mirrored by the generated constant).
//!
//! # Missing DXC is not a build failure
//!
//! Machines without DXC (CI, a bare checkout) must still build the workspace: this script emits an
//! empty artifact table plus a `cargo:warning`, and every RT consumer then uses the runtime DXC
//! fallback. A DXC that *is* found but fails to compile a source is a hard build error — that is a
//! broken artifact, not a missing tool.
//!
//! Every emitted record carries the profile, the exact `-D` set and the FNV-1a 64 hash of the
//! newline-normalised source, so `artifacts`/`tests/parity.rs` can prove the artifact was compiled
//! from the same text and for the same target/entry the catalog describes.
//!
//! # Discovery order
//!
//! 1. `DX12_DXC_EXE` (full path to `dxc.exe`),
//! 2. `DX12_DXC_DIR` (`<dir>/dxc.exe`),
//! 3. `<repo>/tools/dxc/bin/x64/dxc.exe` (the workspace package the oracle looks for),
//! 4. `<repo>/../tools/dxc/bin/x64/dxc.exe` (the legacy layout beside the checkout),
//! 5. the highest `%ProgramFiles(x86)%\Windows Kits\10\bin\*\x64\dxc.exe` (then `%ProgramFiles%`),
//! 6. `dxc.exe` on `PATH`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The DXC target profile every RT library uses.
const TARGET: &str = "lib_6_3";

/// One source to compile into an artifact.
struct Spec {
    /// Catalog id (`ShaderId::<name>`).
    id: &'static str,
    /// Absolute source path.
    source: PathBuf,
    /// Output file name inside `OUT_DIR`.
    output: &'static str,
    /// Define arguments (part of the artifact key).
    defines: &'static [&'static str],
    /// DXC target profile (`lib_6_3` for RT libraries, `cs_6_0` for compute).
    target: &'static str,
    /// DXC `-E` entry point. Empty for a library compile (the container exports the entries).
    entry: &'static str,
    /// `Some((samples, angle_ten_thousandths, static_pattern))` for the authored sun-cone set.
    sun_cone: Option<(u32, u32, bool)>,
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // renderer/crates/shaders -> renderer/crates -> renderer -> repo root.
    let repo = manifest
        .ancestors()
        .nth(3)
        .expect("crate lives at renderer/crates/shaders")
        .to_path_buf();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=DX12_DXC_EXE");
    println!("cargo:rerun-if-env-changed=DX12_DXC_DIR");

    let specs = [
        Spec {
            id: "DxrSmoke",
            source: manifest.join("hlsl").join("dxr_smoke.hlsl"),
            output: "dxr_smoke.dxil",
            defines: &[],
            target: TARGET,
            entry: "",
            sun_cone: None,
        },
        Spec {
            id: "SunMaskProbe",
            source: manifest.join("hlsl").join("sun_mask_probe.hlsl"),
            output: "sun_mask_probe.dxil",
            defines: &[],
            target: TARGET,
            entry: "",
            sun_cone: None,
        },
        Spec {
            id: "RtSunConeShadow",
            source: manifest.join("hlsl").join("rt_sun_cone_shadow.hlsl"),
            output: "rt_sun_cone_shadow_shipped.dxil",
            defines: &[
                "-DRT_SUN_CONE_SAMPLES=4",
                "-DRT_SUN_ANGLE_DEG=0.2670",
                "-DRT_SUN_DYNAMIC_PATTERN=1",
            ],
            target: TARGET,
            entry: "",
            sun_cone: Some((4, 2670, false)),
        },
        Spec {
            id: "RtLighting",
            source: manifest.join("hlsl").join("rt_lighting.hlsl"),
            output: "rt_lighting_shipped.dxil",
            defines: &[
                "-DRT_SUN_CONE_SAMPLES=4",
                "-DRT_SUN_ANGLE_DEG=0.2670",
                "-DRT_SUN_DYNAMIC_PATTERN=1",
                "-DRT_LIGHT_MAX=8",
                "-DRT_SKY_DEPTH_EPS=3e-4",
            ],
            target: TARGET,
            entry: "",
            sun_cone: Some((4, 2670, false)),
        },
        Spec {
            id: "RtReflections",
            source: manifest.join("hlsl").join("rt_reflections.hlsl"),
            output: "rt_reflections_shipped.dxil",
            defines: &[],
            target: TARGET,
            entry: "",
            sun_cone: None,
        },
        Spec {
            id: "RtGbuffer",
            source: manifest.join("hlsl").join("rt_gbuffer.hlsl"),
            output: "rt_gbuffer.dxil",
            defines: &[],
            target: "cs_6_0",
            entry: "CSMain",
            sun_cone: None,
        },
        Spec {
            id: "RtSurfaceClass",
            source: manifest.join("hlsl").join("rt_surface_class.hlsl"),
            output: "rt_surface_class.dxil",
            defines: &[],
            target: TARGET,
            entry: "",
            sun_cone: None,
        },
        Spec {
            id: "RtPathTrace",
            source: manifest.join("hlsl").join("rt_path_trace.hlsl"),
            output: "rt_path_trace.dxil",
            defines: &[],
            target: TARGET,
            entry: "",
            sun_cone: None,
        },
        Spec {
            id: "RrPrepare",
            source: manifest.join("hlsl").join("rr_prepare.hlsl"),
            output: "rr_prepare.dxil",
            defines: &[],
            target: "cs_6_0",
            entry: "CSMain",
            sun_cone: None,
        },
        Spec {
            id: "RrGbufferPrepare",
            source: manifest.join("hlsl").join("rr_gbuffer_prepare.hlsl"),
            output: "rr_gbuffer_prepare.dxil",
            defines: &[],
            target: "cs_6_0",
            entry: "CSMain",
            sun_cone: None,
        },
        Spec {
            id: "RrGbufferResolve",
            source: manifest.join("hlsl").join("rr_gbuffer_resolve.hlsl"),
            output: "rr_gbuffer_resolve.dxil",
            defines: &[],
            target: "cs_6_0",
            entry: "CSMain",
            sun_cone: None,
        },
        Spec {
            id: "HandDenoiseSpatial",
            source: manifest.join("hlsl").join("rt_hand_denoise_spatial.hlsl"),
            output: "rt_hand_denoise_spatial.dxil",
            defines: &[],
            target: "cs_6_0",
            entry: "CSMain",
            sun_cone: None,
        },
        Spec {
            id: "HandDenoiseTemporal",
            source: manifest.join("hlsl").join("rt_hand_denoise_temporal.hlsl"),
            output: "rt_hand_denoise_temporal.dxil",
            defines: &[],
            target: "cs_6_0",
            entry: "CSMain",
            sun_cone: None,
        },
        Spec {
            id: "MvCs",
            source: manifest.join("hlsl").join("ffx").join("mv_cs.hlsl"),
            output: "mv_cs.dxil",
            defines: &[],
            target: "cs_6_0",
            entry: "main",
            sun_cone: None,
        },
        // NRC's seven kernels: the oracle compiles each entry separately with
        // `-T cs_6_5 -E <entry>` (`nrc_gi.cpp:268-311`), so the catalog's `PerEntry` source
        // becomes seven artifacts of the same `ShaderId`, keyed by `BakedArtifact::entry`.
        Spec {
            id: "NrcGi",
            source: manifest.join("hlsl").join("nrc_gi.hlsl"),
            output: "nrc_gi_clear_counters.dxil",
            defines: &[],
            target: "cs_6_5",
            entry: "NrcClearCounters",
            sun_cone: None,
        },
        Spec {
            id: "NrcGi",
            source: manifest.join("hlsl").join("nrc_gi.hlsl"),
            output: "nrc_gi_emit_grid.dxil",
            defines: &[],
            target: "cs_6_5",
            entry: "NrcEmitGrid",
            sun_cone: None,
        },
        Spec {
            id: "NrcGi",
            source: manifest.join("hlsl").join("nrc_gi.hlsl"),
            output: "nrc_gi_trace_samples.dxil",
            defines: &[],
            target: "cs_6_5",
            entry: "NrcTraceSamples",
            sun_cone: None,
        },
        Spec {
            id: "NrcGi",
            source: manifest.join("hlsl").join("nrc_gi.hlsl"),
            output: "nrc_gi_metric.dxil",
            defines: &[],
            target: "cs_6_5",
            entry: "NrcMetric",
            sun_cone: None,
        },
        Spec {
            id: "NrcGi",
            source: manifest.join("hlsl").join("nrc_gi.hlsl"),
            output: "nrc_gi_copy_predictions.dxil",
            defines: &[],
            target: "cs_6_5",
            entry: "NrcCopyPredictions",
            sun_cone: None,
        },
        Spec {
            id: "NrcGi",
            source: manifest.join("hlsl").join("nrc_gi.hlsl"),
            output: "nrc_gi_gi_calib.dxil",
            defines: &[],
            target: "cs_6_5",
            entry: "NrcGiCalib",
            sun_cone: None,
        },
        Spec {
            id: "NrcGi",
            source: manifest.join("hlsl").join("nrc_gi.hlsl"),
            output: "nrc_gi_gi_modulate.dxil",
            defines: &[],
            target: "cs_6_5",
            entry: "NrcGiModulate",
            sun_cone: None,
        },
    ];
    for spec in &specs {
        println!("cargo:rerun-if-changed={}", spec.source.display());
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let generated = out_dir.join("artifacts.rs");
    let Some(dxc) = discover_dxc(&repo) else {
        fs::write(
            &generated,
            "// Built without dxc.exe: every RT consumer falls back to the runtime DXC loader.\n\
             use crate::artifacts::BakedArtifact;\n\
             pub const BAKED_DXC: &str = \"\";\n\
             static ARTIFACTS: [BakedArtifact; 0] = [];\n\
             pub fn baked() -> &'static [BakedArtifact] { &ARTIFACTS }\n",
        )
        .expect("write generated artifacts");
        println!(
            "cargo:warning=redstone-shaders: dxc.exe not found; RT shader artifacts are unavailable \
             and the runtime DXC fallback will be used"
        );
        return;
    };
    let version = dxc_version(&dxc);
    let mut entries = String::new();
    for spec in &specs {
        let output = out_dir.join(spec.output);
        compile(
            &dxc,
            &spec.source,
            &output,
            spec.defines,
            spec.target,
            spec.entry,
        );
        let key = match spec.sun_cone {
            Some((samples, angle, static_pattern)) => format!(
                "Some(crate::artifacts::SunConeDefines::from_ten_thousandths({samples}, {angle}, \
                 {static_pattern}))"
            ),
            None => "None".to_owned(),
        };
        // The artifact's source identity, computed the same way as `redstone_shaders::hash`:
        // FNV-1a 64 over the newline-normalised text. This ties the compiled bytes to the
        // catalog row even though the compiler (not `include_str!`) read the file.
        let source_text = fs::read_to_string(&spec.source)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", spec.source.display()));
        let normalized = source_text.replace("\r\n", "\n");
        let source_hash = fnv1a64(normalized.as_bytes());
        let defines = spec
            .defines
            .iter()
            .map(|define| format!("{define:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        entries.push_str(&format!(
            "    BakedArtifact {{\n        shader: ShaderId::{id},\n        sun_cone: {key},\n        \
             entry: {entry:?},\n        target: {target:?},\n        defines: &[{defines}],\n        \
             source_fnv1a64: 0x{source_hash:016x}u64,\n        bytes: \
             include_bytes!(r\"{path}\"),\n        dxc: BAKED_DXC,\n    }},\n",
            id = spec.id,
            target = spec.target,
            entry = spec.entry,
            path = forward_slashes(&output),
        ));
    }
    let source = format!(
        "// Generated by renderer/crates/shaders/build.rs. Do not edit.\n\
         use crate::artifacts::BakedArtifact;\n\
         use crate::catalog::ShaderId;\n\
         pub const BAKED_DXC: &str = {version:?};\n\
         static ARTIFACTS: [BakedArtifact; {count}] = [\n{entries}];\n\
         pub fn baked() -> &'static [BakedArtifact] {{ &ARTIFACTS }}\n",
        count = specs.len(),
    );
    fs::write(&generated, source).expect("write generated artifacts");
    println!("cargo:rustc-env=REDSTONE_DXC_BUILD={version}");
}

/// Compile one source and verify the DXIL container.
fn compile(dxc: &Path, source: &Path, output: &Path, defines: &[&str], target: &str, entry: &str) {
    let mut command = Command::new(dxc);
    command.args(["-T", target, "-O3", "-HV", "2018"]);
    if !entry.is_empty() {
        // A compute artifact is compiled for its single named entry; the PSO uses the blob
        // directly. Library artifacts have no `-E` and export their entries in the container.
        command.args(["-E", entry]);
    }
    command.args(defines);
    command.arg("-Fo").arg(output).arg(source);
    let result = command
        .output()
        .unwrap_or_else(|error| panic!("failed to run {}: {error}", dxc.display()));
    if !result.status.success() {
        panic!(
            "dxc failed for {} ({}):\n{}",
            source.display(),
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let bytes = fs::read(output).unwrap_or_else(|error| {
        panic!(
            "dxc reported success but wrote no {}: {error}",
            output.display()
        )
    });
    assert!(
        bytes.starts_with(b"DXBC"),
        "dxc output for {} is not a DXIL container",
        source.display()
    );
}

/// The compiler's version line (first line of `--version`), or `"unknown"`.
fn dxc_version(dxc: &Path) -> String {
    let Ok(output) = Command::new(dxc).arg("--version").output() else {
        return "unknown".to_owned();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .unwrap_or("unknown")
        .to_owned()
}

/// Locate `dxc.exe` in the documented order.
fn discover_dxc(repo: &Path) -> Option<PathBuf> {
    if let Some(path) = env_path("DX12_DXC_EXE") {
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(dir) = env_path("DX12_DXC_DIR") {
        let candidate = dir.join("dxc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let candidates = [
        repo.join("tools")
            .join("dxc")
            .join("bin")
            .join("x64")
            .join("dxc.exe"),
        repo.parent()
            .map(|parent| {
                parent
                    .join("tools")
                    .join("dxc")
                    .join("bin")
                    .join("x64")
                    .join("dxc.exe")
            })
            .unwrap_or_default(),
    ];
    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(candidate) = windows_kits_dxc() {
        return Some(candidate);
    }
    // The loader search finds an `dxc.exe` on PATH; the command itself resolves it per call.
    let probe = Command::new("dxc.exe").arg("--version").output();
    probe.ok().map(|_| PathBuf::from("dxc.exe"))
}

fn env_path(name: &str) -> Option<PathBuf> {
    let value = env::var_os(name)?;
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// The highest `Windows Kits\10\bin\<version>\x64\dxc.exe`.
fn windows_kits_dxc() -> Option<PathBuf> {
    for variable in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(root) = env::var_os(variable).map(PathBuf::from) else {
            continue;
        };
        if root.as_os_str().is_empty() {
            continue;
        }
        let bin = root.join("Windows Kits").join("10").join("bin");
        let Ok(entries) = fs::read_dir(&bin) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for version in versions {
            let candidate = version.join("x64").join("dxc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// A path with forward slashes, safe inside an `include_bytes!` raw string on every host.
fn forward_slashes(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// FNV-1a 64-bit, matching `redstone_shaders::digest::fnv1a64`.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
