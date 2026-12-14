//! Black-box contract tests for the W1 shader catalog.
//!
//! These run with `cargo test -p redstone-shaders`, no DXC, no GPU and no
//! Minecraft. They pin the public API the later waves consume: the stable
//! content hash, the RT-library set, the manifest, and that every catalogued
//! C++ source of truth still exists in the frozen oracle tree.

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

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// The `// source sha256 = <64 hex>` line every generated `*_hlsl.h` carries.
fn header_recorded_sha256(relative: &str) -> String {
    let text = read(relative);
    text.lines()
        .find_map(|line| line.strip_prefix("// source sha256 = "))
        .unwrap_or_else(|| panic!("{relative} has no `source sha256` record"))
        .trim()
        .to_owned()
}

#[test]
fn catalog_sizes_are_pinned() {
    assert_eq!(ALL_SHADERS.len(), 23, "authored shader count");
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
            "rt_surface_class"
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
    assert_eq!(hash(ShaderId::RtSunConeShadow), 0x97a7_a89c_dcc0_e0ca);
    assert_eq!(
        source_sha256(ShaderId::RtSunConeShadow),
        "bf0ea4ec027aed5a5b2277df2adde71af80efa8f497e2d511994e9d3482bd58d",
        "must match native/src/rt_sun_cone_hlsl.h's recorded source sha256"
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
        if let Some(header) = shader.cpp_header {
            assert!(
                root.join(header).is_file(),
                "{} missing generated header {header}",
                shader.id.slug()
            );
        }
        // A renderer-owned source lives under the shaders crate, never the frozen tree. NRC is
        // the W5-owned exception: it has a generated C++ header *and* a pinned Rust copy, because
        // that header is stale (see `nrc_pinned_copy_and_stale_header_are_documented`).
        if shader.id == ShaderId::NrcGi {
            assert!(
                shader
                    .source_path
                    .starts_with("renderer/crates/shaders/hlsl/"),
                "{}: the pinned NRC copy must live in the catalog crate",
                shader.id.slug()
            );
        } else if shader.cpp_header.is_none() {
            assert!(
                shader
                    .source_path
                    .starts_with("renderer/crates/shaders/hlsl/"),
                "{}: renderer-owned source must live in the catalog crate",
                shader.id.slug()
            );
        }
    }
}

/// The **exact** C++ raw-string literal contents of a generated `*_hlsl.h`, concatenated.
///
/// This includes every byte the C++ compiler puts in the string: the newline after an
/// opener that ends a line, the newline before the closer, and (for `embed-nrc.ps1`'s
/// chunked headers) one newline per chunk opener. It is the text whose SHA-256 the
/// generator may have recorded; it is *not* necessarily the newline-normalised `.hlsl`
/// text (RT headers gain one harmless leading newline from the generator's layout).
fn generated_header_body(relative: &str) -> String {
    let text = read(relative);
    let start = text
        .find("R\"")
        .unwrap_or_else(|| panic!("{relative} has no raw string literal"))
        + 2;
    let delimiter_end = text[start..]
        .find('(')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("{relative}: malformed raw string literal"));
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
fn cpp_raw_literal(relative: &str, symbol: &str) -> String {
    let raw = read(relative);
    let text = normalize_newlines(&raw).into_owned();
    let marker = format!("const char* {symbol} = R\"(");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("{relative} has no {symbol} literal"))
        + marker.len();
    let end = text[start..]
        .find(")\";")
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("{relative}: {symbol} literal is unterminated"));
    let body = &text[start..end];
    body.strip_prefix('\n').unwrap_or(body).to_owned()
}

#[test]
fn rr_compute_shaders_keep_their_pinned_text() {
    // W5.6 deliverable 1: the legacy prepare is extracted from the frozen C++ literal, not
    // rewritten. The only permitted difference is the compute entry rename `main` → `CSMain`
    // (the build-time cs_6_0 artifacts use `-E CSMain`). A hash change means the HLSL moved.
    let (symbol, slug, pinned_sha, id) = (
        "kPrepareShader",
        "rr_prepare",
        "8ea9474497eeab0827edef01059a1be0119e48cb8d720d7af25a00a97730f6b8",
        ShaderId::RrPrepare,
    );
    let literal = cpp_raw_literal("native/src/fsr_ray_regeneration.cpp", symbol);
    let expected = literal.replace("void main(", "void CSMain(");
    let raw = read(&format!("renderer/crates/shaders/hlsl/{slug}.hlsl"));
    let authored = normalize_newlines(&raw).into_owned();
    assert_eq!(
        authored, expected,
        "{slug}: the authored HLSL drifted from the frozen C++ literal"
    );
    assert_eq!(
        source_sha256(id),
        pinned_sha,
        "{slug}: update the pin deliberately"
    );
    assert_eq!(compile_path(id).as_str(), "build-time-dxc");
    assert_eq!(target(id).as_str(), "cs_6_0");
    assert_eq!(entry(id).names, &["CSMain"]);

    // The G-buffer direct-diffuse pair is a deliberate 2026-12-14 rewrite of the frozen
    // literals (unmodulated radiance per AMD `denoising.md` 5.1.1), so the authored text must
    // differ from the oracle and carry its own pin.
    for (symbol, slug, pinned_sha, id) in [
        (
            "kGbPrepareShader",
            "rr_gbuffer_prepare",
            "ed375365eab7d264ae5df518c55537c9d4fa862cf8c3c2e5cfc542aaee3636b8",
            ShaderId::RrGbufferPrepare,
        ),
        (
            "kGbResolveShader",
            "rr_gbuffer_resolve",
            "f4378ac7ff212de1c5dd2b3d2f171a01be150242b6f4bf6b0fda3664d9088697",
            ShaderId::RrGbufferResolve,
        ),
    ] {
        let literal = cpp_raw_literal("native/src/fsr_ray_regeneration.cpp", symbol);
        let raw = read(&format!("renderer/crates/shaders/hlsl/{slug}.hlsl"));
        let authored = normalize_newlines(&raw).into_owned();
        assert_ne!(
            authored,
            normalize_newlines(&literal.replace("void main(", "void CSMain(")),
            "{slug}: the direct-diffuse contract rewrite must stay deliberate"
        );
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
    //   * the *current* source (renderer/shaders/hlsl/nrc_gi.hlsl == native/shaders, 1303 lines);
    //   * native/src/nrc_gi_hlsl.h records eba62f2b… and embeds the exact body that hashes to
    //     eba62f2b… (1281 lines) — so re-running the generator on that old text would reproduce
    //     it, but it is 22 lines shorter than the current source.
    // The earlier test extracted the chunked literal by dropping every line that was exactly
    // `)NzRcGi"`, which lost the newline after three opener lines and produced a3d64df8…/1278
    // lines — a parser artifact, not a header body. The real delta is 24 removed + 2 added
    // lines (the three 2026-12-11 sanitize/clamp blocks), pinned here.
    const SOURCE_SHA: &str = "ba30a88076ae4fbf234bef57f4511a3df9d75b155e8537f748b1225f513c6b48";
    const DECLARED_SHA: &str = "eba62f2b96d166323b651b5c76447261216dd68d5bbb58091570edebd579cb5e";
    const BODY_SHA: &str = DECLARED_SHA;

    let pinned = read("renderer/crates/shaders/hlsl/nrc_gi.hlsl");
    let frozen = read("native/shaders/nrc_gi.hlsl");
    assert_eq!(
        normalize_newlines(&pinned),
        normalize_newlines(&frozen),
        "the pinned NRC copy must stay byte-identical to the frozen source"
    );
    assert_eq!(
        source_sha256(ShaderId::NrcGi),
        SOURCE_SHA,
        "the catalog's NRC source hash moved; update the pin deliberately"
    );
    assert_eq!(
        sha256_hex(normalize_newlines(&frozen).as_bytes()),
        SOURCE_SHA
    );
    assert_eq!(pinned.lines().count(), 1303);

    let header = "native/src/nrc_gi_hlsl.h";
    assert_eq!(header_recorded_sha256(header), DECLARED_SHA);
    let body = generated_header_body(header);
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
        22,
        "the correct stale-header delta is 22 lines (24 removed, 2 added)"
    );
    // The three 2026-12-11 sanitize/clamp blocks exist in the current source and not in the header.
    for marker in [
        "Sanitize the inference output before it enters the calibration sums",
        "Same sanitize as the calibration",
        "Final belt-and-braces clamp",
    ] {
        assert!(pinned.contains(marker), "source lost marker {marker:?}");
        assert!(
            !body.contains(marker),
            "the header unexpectedly contains {marker:?}; regenerate it and update this pin"
        );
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
    let oracle_sizes = [
        ("NrcClearCounters", 4_396u64),
        ("NrcEmitGrid", 9_852),
        ("NrcTraceSamples", 13_356),
        ("NrcMetric", 7_828),
        ("NrcCopyPredictions", 4_932),
        ("NrcGiCalib", 9_292),
        ("NrcGiModulate", 13_212),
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
    // `ShaderDesc::cpp_sha256` is the hash the generated header *records*, and
    // `oracle_header_sync` compares it against the embedded source. Pin it to the
    // file: when an embed script is re-run, this test demands the catalog data and
    // the header's recorded hash be updated together instead of drifting.
    for shader in ALL_SHADERS {
        let Some(header) = shader.cpp_header else {
            assert!(
                shader.cpp_sha256.is_none(),
                "{} has a hash without a header",
                shader.id.slug()
            );
            continue;
        };
        assert_eq!(
            header_recorded_sha256(header),
            shader.cpp_sha256.expect("authored shader records a hash"),
            "{}: catalog snapshot disagrees with {header}; update ShaderDesc::cpp_sha256",
            shader.id.slug()
        );
    }
}

#[test]
fn pending_shaders_name_a_real_cpp_source_of_truth() {
    let root = repo_root();
    for shader in PENDING_SHADERS {
        let path = root.join(shader.source_of_truth);
        assert!(
            path.is_file(),
            "{} missing {}",
            shader.slug,
            shader.source_of_truth
        );
        let text = read(shader.source_of_truth);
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
    assert!(first.contains("authored=23 pending=6 rt_libraries=3"));
    for shader in ALL_SHADERS {
        assert!(first.contains(shader.id.slug()), "{}", shader.id.slug());
    }
    for shader in PENDING_SHADERS {
        assert!(first.contains(shader.slug), "{}", shader.slug);
    }
}
