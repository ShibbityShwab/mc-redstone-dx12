//! Black-box contract tests for the W1 shader catalog.
//!
//! These run with `cargo test -p redstone-shaders`, no DXC, no GPU and no
//! Minecraft. They pin the public API the later waves consume: the stable
//! content hash, the RT-library set and the manifest.
//!
//! The provenance half of the suite compares the embedded text against the
//! frozen C++ tree at tag `cpp-reference-2026-12-13`. W7 deleted that tree from
//! the working copy, so those comparisons run only when a tag checkout is
//! available: set `REDSTONE_CPP_ORACLE_ROOT` to its repo root (the directory
//! that contains `native/`), e.g.
//!
//! ```powershell
//! git worktree add ..\cpp-oracle cpp-reference-2026-12-13
//! $env:REDSTONE_CPP_ORACLE_ROOT = (Resolve-Path ..\cpp-oracle).Path
//! cargo test -p redstone-shaders
//! ```

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use redstone_shaders::{
    ALL_SHADERS, CPP_RT_LIBRARY_COUNT, CompilePath, HeaderSync, PENDING_SHADERS, ShaderId,
    compile_path, descriptor, entry, fnv1a64, hash, manifest, normalize_newlines,
    oracle_header_sync, rt_library_count, sha256_hex, source, source_sha256, target,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("crate lives at renderer/crates/shaders")
        .to_path_buf()
}

/// Root of a checkout that still has the frozen C++ tree, if one is available.
///
/// `REDSTONE_CPP_ORACLE_ROOT` wins; otherwise the current checkout is used when
/// its `native/` directory still exists (pre-W7 branches and tag worktrees).
fn oracle_root() -> Option<PathBuf> {
    let root = std::env::var_os("REDSTONE_CPP_ORACLE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(repo_root);
    root.join("native").is_dir().then_some(root)
}

/// Read a repo-relative file from the frozen oracle tree, if present.
fn read_oracle(relative: &str) -> Option<String> {
    let root = oracle_root()?;
    std::fs::read_to_string(root.join(relative)).ok()
}

/// Print the standard skip note, so a green run cannot look like the comparison
/// actually executed.
fn note_oracle_skip(what: &str) {
    eprintln!(
        "{what}: skipped - frozen C++ oracle tree absent \
         (set REDSTONE_CPP_ORACLE_ROOT to a cpp-reference-2026-12-13 checkout)"
    );
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// The `// source sha256 = <64 hex>` line every generated `*_hlsl.h` carried.
fn header_recorded_sha256(text: &str) -> String {
    text.lines()
        .find_map(|line| line.strip_prefix("// source sha256 = "))
        .unwrap_or_else(|| panic!("the frozen generated header has no `source sha256` record"))
        .trim()
        .to_owned()
}

#[test]
fn catalog_sizes_are_pinned() {
    assert_eq!(ALL_SHADERS.len(), 24, "authored shader count");
    assert_eq!(
        PENDING_SHADERS.len(),
        6,
        "pending (oracle-only) shader count"
    );
    assert_eq!(ShaderId::ALL.len(), ALL_SHADERS.len());
    assert_eq!(
        ALL_SHADERS
            .iter()
            .map(|shader| shader.id.slug())
            .collect::<Vec<_>>(),
        [
            "rt_sun_cone_shadow",
            "rt_lighting",
            "rt_reflections",
            "nrc_gi",
            "rr_prepare",
            "rr_gbuffer_prepare",
            "rr_gbuffer_resolve",
            "dxr_smoke",
            "sun_mask_probe",
            "rt_gbuffer",
            "rt_hand_denoise_spatial",
            "rt_hand_denoise_temporal",
            "mv_cs",
            "blit_vs",
            "blit_ps",
            "blit_hud_ps",
            "blit_sharpen_ps",
            "blit_hdr_ps",
            "blit_hdr_sharpen_ps",
            "blit_hdr_hud_ps",
            "framegen_ps",
            "framegen_hdr_ps",
            "rt_surface_class",
            "rt_path_trace"
        ]
    );
}

#[test]
fn every_authored_shader_is_embedded_and_hashed() {
    for shader in ALL_SHADERS {
        assert!(
            !source(shader.id).is_empty(),
            "{} embedded no source",
            shader.id.slug()
        );
        // The public hash is exactly FNV-1a over the newline-normalised source.
        assert_eq!(
            hash(shader.id),
            fnv1a64(normalize_newlines(source(shader.id)).as_bytes()),
            "{} hash definition drifted",
            shader.id.slug()
        );
        assert_eq!(source_sha256(shader.id).len(), 64);
        // The profile must match the compiler that produces the artifact: DXC targets are DXIL
        // (SM 6.x), `D3DCompile` targets are DXBC (SM 5.1). The present family is the latter.
        match compile_path(shader.id) {
            CompilePath::BuildTimeDxc | CompilePath::RuntimeDxc => {
                assert!(target(shader.id).is_dxil(), "{}", shader.id.slug());
            }
            CompilePath::RuntimeD3DCompile => {
                assert!(!target(shader.id).is_dxil(), "{}", shader.id.slug());
            }
            other => panic!("{} uses {other:?}", shader.id.slug()),
        }
        assert!(!target(shader.id).as_str().is_empty());
        assert!(!entry(shader.id).names.is_empty());
        assert!(!compile_path(shader.id).as_str().is_empty());
    }
}

#[test]
fn stable_hash_snapshot_for_one_shader() {
    // Pinned snapshot: a changed value means the embedded HLSL text changed
    // (or the hash algorithm / newline normalisation did). Updating the shader
    // is allowed — update this constant in the same commit and say why.
    // Rust revision 2026-12-20: the diagnostic miss probe now runs on a 1-in-16 lattice instead
    // of tracing one extra full-resolution DXR ray per pixel. The frozen C++ source is unchanged
    // at tag cpp-reference-2026-12-13; this snapshot describes the embedded Rust source.
    assert_eq!(hash(ShaderId::RtSunConeShadow), 0xa7a8_3437_13c3_9ac2);
    assert_eq!(
        source_sha256(ShaderId::RtSunConeShadow),
        "8a6fc1069c4e639449233fbd0ce28e4cac288ba16c23939f60fd84d648e08b2a",
        "must match the revised Rust source snapshot (oracle text frozen at cpp-reference-2026-12-13)"
    );
}

#[test]
fn rt_library_count_matches_the_cpp_oracle() {
    let libraries: Vec<&str> = ALL_SHADERS
        .iter()
        .filter(|shader| target(shader.id).as_str() == "lib_6_3" && shader.cpp_header.is_some())
        .map(|shader| shader.id.slug())
        .collect();
    assert_eq!(
        libraries,
        ["rt_sun_cone_shadow", "rt_lighting", "rt_reflections"],
        "dx12_rt_scene.cpp builds three lib_6_3 state objects"
    );
    assert_eq!(libraries.len(), CPP_RT_LIBRARY_COUNT);
    assert_eq!(rt_library_count(), CPP_RT_LIBRARY_COUNT);
}

#[test]
fn authored_catalog_paths_exist() {
    let root = repo_root();
    for shader in ALL_SHADERS {
        assert!(
            root.join(shader.source_path).is_file(),
            "{} missing {}",
            shader.id.slug(),
            shader.source_path
        );
        // The generated C++ headers moved out of the working tree at W7. When an oracle
        // checkout is present, still prove the historical path resolves there.
        if let (Some(header), Some(oracle)) = (shader.cpp_header, oracle_root()) {
            assert!(
                oracle.join(header).is_file(),
                "{} missing frozen generated header {header}",
                shader.id.slug()
            );
        }
        // After W7 every authored source lives in the catalog crate; the frozen tree is
        // provenance only.
        assert!(
            shader
                .source_path
                .starts_with("renderer/crates/shaders/hlsl/"),
            "{}: authored source must live in the catalog crate",
            shader.id.slug()
        );
    }
}

/// The **exact** C++ raw-string literal contents of a generated `*_hlsl.h`, concatenated.
///
/// This includes every byte the C++ compiler puts in the string: the newline after an
/// opener that ends a line, the newline before the closer, and (for `embed-nrc.ps1`'s
/// chunked headers) one newline per chunk opener. It is the text whose SHA-256 the
/// generator may have recorded; it is *not* necessarily the newline-normalised `.hlsl`
/// text (RT headers gain one harmless leading newline from the generator's layout).
///
/// Takes the header text so the caller can supply the frozen tree's copy: the generated
/// headers left the working tree at W7 and are read through [`read_oracle`].
fn generated_header_body(text: &str) -> String {
    let start = text
        .find("R\"")
        .unwrap_or_else(|| panic!("the generated header has no raw string literal"))
        + 2;
    let delimiter_end = text[start..]
        .find('(')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("the generated header has a malformed raw string literal"));
    let delimiter = &text[start..delimiter_end];
    let opener = format!("R\"{delimiter}(");
    let closer = format!("){delimiter}\"");
    let mut inside = false;
    let mut body = String::new();
    for line in text.lines() {
        if inside && line.starts_with(&closer) {
            inside = false;
            continue;
        }
        if let Some(position) = line.find(&opener) {
            inside = true;
            body.push_str(&line[position + opener.len()..]);
            body.push('\n');
            continue;
        }
        if inside {
            body.push_str(line);
            body.push('\n');
        }
    }
    body
}

/// One `const char* <symbol> = R"(...)"` literal from the frozen C++ host, minus the leading
/// newline the literal opener carries and with newlines normalised.
fn cpp_raw_literal(raw: &str, symbol: &str) -> String {
    let text = normalize_newlines(raw).into_owned();
    let marker = format!("const char* {symbol} = R\"(");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("the frozen C++ host has no {symbol} literal"))
        + marker.len();
    let end = text[start..]
        .find(")\";")
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("{symbol} literal is unterminated"));
    let body = &text[start..end];
    body.strip_prefix('\n').unwrap_or(body).to_owned()
}

#[test]
fn rr_compute_shaders_keep_their_pinned_text() {
    // The legacy prepare is extracted from the frozen C++ literal; only the compute entry is
    // renamed `main` → `CSMain` (the build-time cs_6_0 artifacts use `-E CSMain`).
    let (symbol, slug, pinned_sha, id) = (
        "kPrepareShader",
        "rr_prepare",
        "8ea9474497eeab0827edef01059a1be0119e48cb8d720d7af25a00a97730f6b8",
        ShaderId::RrPrepare,
    );
    let raw = read(&format!("renderer/crates/shaders/hlsl/{slug}.hlsl"));
    let authored = normalize_newlines(&raw).into_owned();
    match read_oracle("native/src/fsr_ray_regeneration.cpp") {
        Some(frozen) => {
            let literal = cpp_raw_literal(&frozen, symbol);
            let expected = literal.replace("void main(", "void CSMain(");
            assert_eq!(
                authored, expected,
                "{slug}: the authored HLSL drifted from the frozen C++ literal"
            );
        }
        None => note_oracle_skip(&format!("{slug} verbatim-literal comparison")),
    }
    assert_eq!(
        source_sha256(id),
        pinned_sha,
        "{slug}: update the pin deliberately"
    );
    assert_eq!(compile_path(id).as_str(), "build-time-dxc");
    assert_eq!(target(id).as_str(), "cs_6_0");
    assert_eq!(entry(id).names, &["CSMain"]);

    // The G-buffer direct-diffuse pair is a deliberate 2026-12-14 rewrite of the frozen
    // literals, gated by the `DX12_RT_COMPOSITE` opt-in word (`gPad.x`): the default branch of
    // each shader is the old albedo-modulated model, the opt-in branch is AMD's unmodulated
    // radiance contract (`denoising.md` 5.1.1). The authored text must diverge from the oracle
    // on purpose and carry its own pin.
    for (symbol, slug, pinned_sha, id) in [
        (
            "kGbPrepareShader",
            "rr_gbuffer_prepare",
            "ee21a7ef733092020291945f3b33627c8fe6857a1e642cd19d6ac6123fa67d76",
            ShaderId::RrGbufferPrepare,
        ),
        (
            "kGbResolveShader",
            "rr_gbuffer_resolve",
            "6db26a42567a1108ceaef048bf4af8f401dfbd060aef6aad722da0c06ded8243",
            ShaderId::RrGbufferResolve,
        ),
    ] {
        let raw = read(&format!("renderer/crates/shaders/hlsl/{slug}.hlsl"));
        let authored = normalize_newlines(&raw).into_owned();
        match read_oracle("native/src/fsr_ray_regeneration.cpp") {
            Some(frozen) => {
                let literal = cpp_raw_literal(&frozen, symbol);
                assert_ne!(
                    authored,
                    normalize_newlines(&literal.replace("void main(", "void CSMain(")).into_owned(),
                    "{slug}: the direct-diffuse contract rewrite must stay deliberate"
                );
            }
            None => note_oracle_skip(&format!("{slug} rewrite comparison")),
        }
        assert_eq!(
            source_sha256(id),
            pinned_sha,
            "{slug}: update the pin deliberately"
        );
        assert_eq!(compile_path(id).as_str(), "build-time-dxc");
        assert_eq!(target(id).as_str(), "cs_6_0");
        assert_eq!(entry(id).names, &["CSMain"]);
    }
    // The three rows are no longer "pending" (the C++ literals now have a Rust source of truth).
    for slug in [
        "rr_prepare_cs",
        "rr_gbuffer_prepare_cs",
        "rr_gbuffer_resolve_cs",
    ] {
        assert!(
            !PENDING_SHADERS.iter().any(|shader| shader.slug == slug),
            "{slug} still has a PENDING_SHADERS row"
        );
    }
}

#[test]
fn nrc_pinned_copy_and_stale_header_are_documented() {
    // W5's NRC prerequisite. The header is an *older but self-consistent* revision:
    //   * the *current* source (renderer/crates/shaders/hlsl/nrc_gi.hlsl, 1726 lines);
    //   * native/src/nrc_gi_hlsl.h records eba62f2b… and embeds the exact body that hashes to
    //     eba62f2b… (1281 lines) — so re-running the generator on that old text would reproduce
    //     it, but it is 304 lines shorter than the current source (the path-trace bridge added
    //     48 lines; the 2026-12-20 bridge-safety tuning added 143 more: per-cell filtered target
    //     + edge/firefly rejection + agreement gate, gain cap, longer ramp and bound; the
    //     second 2026-12-20 investigation added 94 more: coprime training stride that covers
    //     every grid cell, and the display-linear relative-normalised signed correction; round 9
    //     added 57 lines: path-primary guide SRVs t4/t5 and the guide-fed MakeRecord path with a
    //     per-cell raster fallback).
    // The earlier test extracted the chunked literal by dropping every line that was exactly
    // `)NzRcGi"`, which lost the newline after three opener lines and produced a3d64df8…/1278
    // lines — a parser artifact, not a header body. The real delta is 24 removed + 2 added
    // lines (the three 2026-12-11 sanitize/clamp blocks), pinned here.
    const SOURCE_SHA: &str = "87f9ec0cc0fbbefd83df8583dea158352d7de630b352e30c1c8c5acc42fa8988";
    const DECLARED_SHA: &str = "eba62f2b96d166323b651b5c76447261216dd68d5bbb58091570edebd579cb5e";
    const BODY_SHA: &str = DECLARED_SHA;

    let pinned = read("renderer/crates/shaders/hlsl/nrc_gi.hlsl");
    assert_eq!(
        source_sha256(ShaderId::NrcGi),
        SOURCE_SHA,
        "the catalog's NRC source hash moved; update the pin deliberately"
    );
    assert_eq!(
        sha256_hex(normalize_newlines(&pinned).as_bytes()),
        SOURCE_SHA
    );
    assert_eq!(pinned.lines().count(), 1726);
    // The three 2026-12-11 sanitize/clamp blocks are in the pinned source.
    for marker in [
        "Sanitize the inference output before it enters the calibration sums",
        "Same sanitize as the calibration",
        "Final belt-and-braces clamp",
    ] {
        assert!(pinned.contains(marker), "source lost marker {marker:?}");
    }

    assert_eq!(
        descriptor(ShaderId::NrcGi).cpp_body_sha256,
        None,
        "the header body matches its recorded hash; cpp_body_sha256 is only for a \
         recording/body disagreement"
    );
    assert_eq!(
        oracle_header_sync(ShaderId::NrcGi),
        HeaderSync::Stale {
            recorded: DECLARED_SHA
        }
    );
    assert_eq!(compile_path(ShaderId::NrcGi).as_str(), "build-time-dxc");

    // The file-level half of this test documents the frozen tree; it needs a tag check-out.
    match (
        read_oracle("native/shaders/nrc_gi.hlsl"),
        read_oracle("native/src/nrc_gi_hlsl.h"),
    ) {
        (Some(frozen), Some(header)) => {
            assert_eq!(
                normalize_newlines(&pinned),
                normalize_newlines(&frozen),
                "the pinned NRC copy must stay byte-identical to the frozen source"
            );
            assert_eq!(header_recorded_sha256(&header), DECLARED_SHA);
            let body = generated_header_body(&header);
            assert_eq!(
                sha256_hex(normalize_newlines(&body).as_bytes()),
                BODY_SHA,
                "the header's recorded hash must equal the exact body it embeds"
            );
            assert_ne!(
                normalize_newlines(&body),
                normalize_newlines(&pinned),
                "the header body is stale relative to the current source"
            );
            assert_eq!(body.lines().count(), 1281);
            assert_eq!(
                pinned.lines().count() - body.lines().count(),
                445,
                "the correct stale-header delta is 445 lines (70 at wave 1 + 143 for the \
                 2026-12-20 bridge-safety tuning + 94 for the second bridge investigation + 81 \
                 for the bridge GPU-cost pass + 57 for the path-primary NRC guide inputs)"
            );
            for marker in [
                "Sanitize the inference output before it enters the calibration sums",
                "Same sanitize as the calibration",
                "Final belt-and-braces clamp",
            ] {
                assert!(
                    !body.contains(marker),
                    "the header unexpectedly contains {marker:?}; update this pin"
                );
            }
        }
        _ => note_oracle_skip("NRC pinned-copy/header comparison"),
    }
}

#[test]
fn nrc_entries_are_seven_build_time_cs_6_5_artifacts() {
    // W5.7 deliverable 1: the seven NRC kernels are compiled one artifact per entry with the
    // oracle's exact profile (`nrc_gi.cpp:268-311`), not one library compile and not source-only.
    use redstone_shaders::{EntryKind, baked_artifacts, baked_dxc, find_shader_entry};

    assert_eq!(entry(ShaderId::NrcGi).kind, EntryKind::PerEntry);
    assert_eq!(target(ShaderId::NrcGi).as_str(), "cs_6_5");
    assert_eq!(compile_path(ShaderId::NrcGi).as_str(), "build-time-dxc");
    let names = entry(ShaderId::NrcGi).names;
    assert_eq!(
        names,
        &[
            "NrcClearCounters",
            "NrcEmitGrid",
            "NrcTraceSamples",
            "NrcMetric",
            "NrcCopyPredictions",
            "NrcGiCalib",
            "NrcGiModulate",
        ],
        "the entry names are the frozen kShaderEntries[] order (nrc_gi.cpp:413-416)"
    );

    // The frozen host logged each runtime compile's size. Those are the oracle's own artifacts
    // (nrc_gi.cpp:880): a Rust artifact outside ±10% means the wrong entry (or a rewritten shader)
    // was compiled. The exact size is DXC-version dependent, so the bound is deliberate.
    //
    // F-013-A tuning (2026-12-20): NrcEmitGrid and NrcGiModulate were deliberately extended
    // (per-cell filtered path target + edge/firefly rejection in EmitGrid; agreement gate, gain
    // cap and bound in Modulate) and their artifacts now exceed the frozen oracle's ±10% band
    // (12116 B vs 9852 B and 15672 B vs 13212 B on the current DXC). The size guard is kept,
    // re-based on the measured authored artifacts for those two entries; the other five stay on
    // the frozen oracle numbers. The second bridge investigation (coprime training stride in
    // NrcTraceSamples; display-linear relative-normalised correction in NrcGiModulate) re-based
    // NrcTraceSamples 13356 -> 14460 and NrcGiModulate 15672 -> 15668; NrcEmitGrid stayed at
    // 12116. The bridge GPU-cost pass (warp-aggregated slot allocation in NrcEmitGrid,
    // deferred targets in NrcTraceSamples, closed-gate early-out in NrcGiModulate) measured
    // NrcEmitGrid 12752, NrcTraceSamples 16572, NrcGiModulate 15836; the other four are
    // unchanged. Round 9 (F-013-A path-primary NRC guide inputs: t4/t5 SRVs and the guide-fed
    // MakeRecord with raster fallback) re-measured on this DXC: NrcEmitGrid 12752 -> 13500 and
    // NrcTraceSamples 16572 -> 17368 (both call MakeRecord with the cell index now and load the
    // guides); NrcGiModulate stayed 15836. A rewrite is meant to trip this pin and be re-based
    // explicitly.
    let oracle_sizes = [
        ("NrcClearCounters", 4_396u64),
        ("NrcEmitGrid", 13_500),
        ("NrcTraceSamples", 17_368),
        ("NrcMetric", 7_828),
        ("NrcCopyPredictions", 4_932),
        ("NrcGiCalib", 9_292),
        ("NrcGiModulate", 15_836),
    ];
    let mut seen = 0usize;
    for (name, oracle_size) in oracle_sizes {
        let Some(artifact) = find_shader_entry(ShaderId::NrcGi, name) else {
            // A build without dxc.exe has an empty table; the catalog contract still holds and the
            // live path refuses with a typed error (tested by redstone-ffx).
            assert!(
                baked_dxc().is_empty() || baked_artifacts().is_empty(),
                "{name} missing from a build that produced artifacts"
            );
            continue;
        };
        seen += 1;
        assert_eq!(artifact.entry, name);
        assert_eq!(artifact.shader, ShaderId::NrcGi);
        assert!(
            artifact.bytes.starts_with(b"DXBC"),
            "{name} is not a DXIL container"
        );
        let size = artifact.bytes.len() as u64;
        let low = oracle_size * 9 / 10;
        let high = oracle_size * 11 / 10 + 256;
        assert!(
            (low..=high).contains(&size),
            "{name}: artifact is {size} B, oracle compiled {oracle_size} B (expected {low}..={high})"
        );
    }
    if !baked_dxc().is_empty() {
        assert_eq!(seen, 7, "every NRC entry must have its own artifact");
    }
}

#[test]
fn recorded_cpp_hash_snapshot_matches_the_generated_header() {
    // `ShaderDesc::cpp_sha256` is the hash the generated header recorded, and
    // `oracle_header_sync` compares it against the embedded source. Pin it to the
    // frozen file when a tag check-out is available: the catalog data and the
    // header's recorded hash must move together instead of drifting.
    let mut skipped = 0usize;
    for shader in ALL_SHADERS {
        let Some(header) = shader.cpp_header else {
            assert!(
                shader.cpp_sha256.is_none(),
                "{} has a hash without a header",
                shader.id.slug()
            );
            continue;
        };
        let recorded = shader.cpp_sha256.expect("authored shader records a hash");
        assert_eq!(recorded.len(), 64, "{} sha256 length", shader.id.slug());
        let Some(text) = read_oracle(header) else {
            skipped += 1;
            continue;
        };
        assert_eq!(
            header_recorded_sha256(&text),
            recorded,
            "{}: catalog snapshot disagrees with {header}; update ShaderDesc::cpp_sha256",
            shader.id.slug()
        );
    }
    if skipped > 0 {
        note_oracle_skip(&format!("{skipped} generated-header snapshot(s)"));
    }
}

#[test]
fn pending_shaders_name_a_real_cpp_source_of_truth() {
    // The paths are provenance into the frozen tag; only a tag check-out can prove them.
    let Some(root) = oracle_root() else {
        for shader in PENDING_SHADERS {
            assert!(
                shader.source_of_truth.starts_with("native/src/"),
                "{} source_of_truth should be a frozen C++ path",
                shader.slug
            );
            assert!(!shader.source_of_truth.is_empty(), "{}", shader.slug);
        }
        note_oracle_skip("pending-shader source-of-truth check");
        return;
    };
    for shader in PENDING_SHADERS {
        let path = root.join(shader.source_of_truth);
        assert!(
            path.is_file(),
            "{} missing {}",
            shader.slug,
            shader.source_of_truth
        );
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        // `definition` is "<symbol> (<where>)" / "<a> + <b> (<where>)"; every
        // C++ symbol in it must still be defined by that file.
        let symbols = shader
            .definition
            .split(" (")
            .next()
            .unwrap_or_default()
            .split(" + ");
        for symbol in symbols {
            assert!(
                text.contains(symbol),
                "{}: {} no longer contains `{symbol}`",
                shader.slug,
                shader.source_of_truth
            );
        }
    }
}

#[test]
fn pending_shaders_do_not_duplicate_authored_sources() {
    let authored: HashSet<&str> = ALL_SHADERS
        .iter()
        .map(|shader| shader.source_path)
        .collect();
    for shader in PENDING_SHADERS {
        assert!(
            !authored.contains(shader.source_of_truth),
            "{} points at an embedded source; it belongs in ALL_SHADERS",
            shader.slug
        );
    }
    // Several pending shaders legitimately share one C++ file (one literal per
    // shader), so the uniqueness key is the catalog slug, not the path.
    let slugs: HashSet<&str> = PENDING_SHADERS.iter().map(|shader| shader.slug).collect();
    assert_eq!(slugs.len(), PENDING_SHADERS.len(), "duplicate pending slug");
}

#[test]
fn manifest_is_stable_and_covers_both_tiers() {
    let first = manifest();
    assert_eq!(first, manifest());
    assert!(first.starts_with("redstone-shaders catalog v1\n"));
    assert!(first.contains("authored=24 pending=6 rt_libraries=3"));
    for shader in ALL_SHADERS {
        assert!(first.contains(shader.id.slug()), "{}", shader.id.slug());
    }
    for shader in PENDING_SHADERS {
        assert!(first.contains(shader.slug), "{}", shader.slug);
    }
}
