//! Shader-parity audit (2026-12-14): C++ oracle tree vs Rust catalog/artifacts.
//!
//! The catalog's own tests pin the public API. This file pins the **mapping** the catalog
//! claims, so a C++ literal/source/blob that has no Rust counterpart, a generated header
//! whose recording disagrees with its body, or a build-time artifact compiled for the
//! wrong profile/entry/source fails without a GPU, a running client or a hand-run audit.
//!
//! Categories:
//! * authored `.hlsl` files in `native/shaders/` -> [`ALL_SHADERS`];
//! * inline `const char* k... = R"(...)` literals -> authored (verbatim or documented port)
//!   or a `PENDING_SHADERS` row;
//! * the blit/HDR/CAS/HUD/frame-generation literals in `dx12_blit_shaders.h` -> pending rows
//!   plus the inline Rust copies in `redstone-native::blit` (byte-identical for the six
//!   ported bodies, deliberately different for the fullscreen-triangle VS);
//! * checked-in DXIL blobs (`*_bytes.h`) -> pending `EmbeddedDxil` rows;
//! * build-time `BakedArtifact` rows -> catalog `ShaderId`/target/entry/defines/source hash.
//!
//! Evidence and the remaining gaps are in
//! `renderer/docs/SHADER-PARITY-AUDIT-2026-12-14.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use redstone_shaders::{
    ALL_SHADERS, CompilePath, EntryKind, HeaderSync, PENDING_SHADERS, ShaderId, baked_artifacts,
    baked_dxc, compile_path, descriptor, entry, hash, normalize_newlines, oracle_header_sync,
    sha256_hex, source, source_sha256, target,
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

fn sha(text: &str) -> String {
    sha256_hex(normalize_newlines(text).as_bytes())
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

/// The exact C++ raw-string literal contents of a generated `*_hlsl.h`, concatenated.
///
/// Includes every generator-layout newline the compiler sees: the newline after an opener
/// that ends a line, the newline before the closer, and one per chunk opener in the
/// `embed-nrc.ps1` layout. `SHA-256` of this string is what the NRC header records.
fn generated_header_body(relative: &str) -> String {
    let text = read(relative);
    let raw_start = text
        .find("R\"")
        .unwrap_or_else(|| panic!("{relative} has no raw string literal"))
        + 2;
    let delimiter_end = text[raw_start..]
        .find('(')
        .map(|offset| raw_start + offset)
        .unwrap_or_else(|| panic!("{relative}: malformed raw string literal"));
    let delimiter = &text[raw_start..delimiter_end];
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

/// One `const char* <symbol> = R"(...)"` literal from a C++ host file.
fn cpp_raw_literal(relative: &str, symbol: &str) -> String {
    let text = normalize_newlines(&read(relative)).into_owned();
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

/// All `const char* k... = R"(` symbols defined by a C++ file.
fn cpp_raw_literal_symbols(relative: &str) -> BTreeSet<String> {
    let text = read(relative);
    let mut symbols = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("const char* ") else {
            continue;
        };
        let Some(symbol) = rest.split_whitespace().next() else {
            continue;
        };
        if rest.contains("= R\"(") && !symbol.is_empty() {
            symbols.insert(symbol.trim_end_matches("[]").to_owned());
        }
    }
    symbols
}

fn unescape_cpp(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Concatenate every C string literal in `region`.
fn string_literals(region: &str) -> String {
    let mut out = String::new();
    let mut chars = region.chars();
    while let Some(character) = chars.next() {
        if character != '"' {
            continue;
        }
        let mut literal = String::new();
        while let Some(next) = chars.next() {
            if next == '\\' {
                literal.push('\\');
                if let Some(escaped) = chars.next() {
                    literal.push(escaped);
                }
            } else if next == '"' {
                break;
            } else {
                literal.push(next);
            }
        }
        out.push_str(&unescape_cpp(&literal));
    }
    out
}

/// One `inline constexpr char NAME[] = "..."...;` literal from `dx12_blit_shaders.h`.
fn cpp_blit_literal(symbol: &str) -> String {
    let text = normalize_newlines(&read("native/src/dx12_blit_shaders.h")).into_owned();
    let marker = format!("inline constexpr char {symbol}[] =");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("dx12_blit_shaders.h has no {symbol}"))
        + marker.len();
    let end = text[start..]
        .find(";\n")
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("{symbol} literal is unterminated"));
    string_literals(&text[start..end])
}

/// One `const NAME: &str = concat!("..."...);` constant from `blit.rs`.
fn rust_blit_literal(symbol: &str) -> String {
    let text = normalize_newlines(&read("renderer/crates/native/src/blit.rs")).into_owned();
    let marker = format!("const {symbol}: &str = concat!(");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("blit.rs has no {symbol}"))
        + marker.len();
    let end = text[start..]
        .find("\n);")
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("{symbol} literal is unterminated"));
    string_literals(&text[start..end])
}

/// Comment-only and blank lines removed, so a ported shader can be compared by code.
fn code_lines(text: &str) -> Vec<String> {
    normalize_newlines(text)
        .lines()
        .map(str::trim_end)
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.is_empty() && !trimmed.starts_with("//")
        })
        .map(str::to_owned)
        .collect()
}

fn pending(slug: &str) -> &'static redstone_shaders::PendingShader {
    PENDING_SHADERS
        .iter()
        .find(|shader| shader.slug == slug)
        .unwrap_or_else(|| panic!("PENDING_SHADERS has no {slug}"))
}

fn authored(id: ShaderId) -> &'static redstone_shaders::ShaderDesc {
    descriptor(id)
}

#[test]
fn every_native_hlsl_source_is_catalogued() {
    let mut native_hlsl = BTreeSet::new();
    for entry in std::fs::read_dir(repo_root().join("native/shaders")).expect("native/shaders") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("hlsl") {
            native_hlsl.insert(
                path.strip_prefix(repo_root())
                    .expect("relative")
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    assert_eq!(
        native_hlsl,
        BTreeSet::from([
            "native/shaders/nrc_gi.hlsl".to_owned(),
            "native/shaders/rt_lighting.hlsl".to_owned(),
            "native/shaders/rt_reflections.hlsl".to_owned(),
            "native/shaders/rt_sun_cone_shadow.hlsl".to_owned(),
        ]),
        "the frozen tree's authored HLSL inventory moved; map the new file in the catalog"
    );
    for relative in &native_hlsl {
        let matched = ALL_SHADERS
            .iter()
            .any(|shader| shader.source_path == relative.as_str());
        let nrc_pinned = relative == "native/shaders/nrc_gi.hlsl"
            && normalize_newlines(&read(relative)) == normalize_newlines(source(ShaderId::NrcGi));
        assert!(
            matched || nrc_pinned,
            "{relative} has no catalog entry (matched={matched}, nrc_pinned={nrc_pinned})"
        );
    }
    // The harness-only diagnostic raygen is deliberately not part of the shipped catalog.
    assert!(read("native/tests/debug_probe.hlsl").contains("RayGen"));
}

#[test]
fn generated_headers_match_their_recorded_hashes() {
    let mut generated = BTreeSet::new();
    for shader in ALL_SHADERS {
        let Some(header) = shader.cpp_header else {
            continue;
        };
        assert!(
            generated.insert(header.to_owned()),
            "two catalog rows share the generated header {header}"
        );
        assert_eq!(
            header_recorded_sha256(header),
            shader.cpp_sha256.expect("generated header records a hash"),
            "{}: catalog snapshot disagrees with {header}",
            shader.id.slug()
        );
        let body = generated_header_body(header);
        match oracle_header_sync(shader.id) {
            HeaderSync::NotGenerated => unreachable!("cpp_header is Some"),
            HeaderSync::InSync => {
                // The generator layout adds one newline after the opener; strip exactly that
                // formatting byte. The rest must be byte-identical to the authored source.
                let authored_body = body.strip_prefix('\n').unwrap_or(&body);
                assert_eq!(
                    sha(authored_body),
                    source_sha256(shader.id),
                    "{}: {header} embeds a body that differs from the authored .hlsl",
                    shader.id.slug()
                );
                assert!(shader.cpp_body_sha256.is_none());
            }
            HeaderSync::Stale { recorded } => {
                // Stale is a *source* difference, not a recording/body disagreement: the
                // recorded hash must still identify the exact body the header embeds.
                assert_eq!(
                    sha(&body),
                    recorded,
                    "{}: {header} records a hash its body does not match",
                    shader.id.slug()
                );
                assert_ne!(
                    normalize_newlines(&body),
                    normalize_newlines(source(shader.id)),
                    "{}: reported stale but its body equals the authored source",
                    shader.id.slug()
                );
                assert_eq!(
                    shader.cpp_body_sha256,
                    None,
                    "{}: cpp_body_sha256 is only for a recording/body disagreement",
                    shader.id.slug()
                );
            }
        }
    }
    let mut files = BTreeSet::new();
    for entry in std::fs::read_dir(repo_root().join("native/src")).expect("native/src") {
        let path = entry.expect("dir entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.ends_with("_hlsl.h") {
            files.insert(format!("native/src/{name}"));
        }
    }
    assert_eq!(
        files, generated,
        "a generated *_hlsl.h has no catalog row (or vice versa)"
    );
}

#[test]
fn inline_cpp_literals_are_accounted_for() {
    let expected_symbols: BTreeMap<&str, BTreeSet<String>> = BTreeMap::from([
        (
            "native/src/fsr_ray_regeneration.cpp",
            BTreeSet::from([
                "kGbPrepareShader".to_owned(),
                "kGbResolveShader".to_owned(),
                "kPrepareShader".to_owned(),
            ]),
        ),
        (
            "native/src/ngx_dlss_render.cpp",
            BTreeSet::from(["kMvShader".to_owned()]),
        ),
        (
            "native/src/rt_gbuffer.cpp",
            BTreeSet::from(["kGbufShader".to_owned()]),
        ),
        (
            "native/src/rt_hand_denoise.cpp",
            BTreeSet::from([
                "kCbuffer".to_owned(),
                "kSpatialShader".to_owned(),
                "kTemporalShader".to_owned(),
            ]),
        ),
    ]);
    for (file, symbols) in &expected_symbols {
        assert_eq!(
            &cpp_raw_literal_symbols(file),
            symbols,
            "{file}: raw shader literal inventory moved; update this audit"
        );
    }

    // Ray Regeneration: verbatim + the single entry rename `main` -> `CSMain`.
    let rr = [
        (
            "kPrepareShader",
            "rr_prepare",
            ShaderId::RrPrepare,
            "360404a8aa656d9a9c8fe80648da2ea54029840964d09ef7989eb916f1b1fa67",
            "8ea9474497eeab0827edef01059a1be0119e48cb8d720d7af25a00a97730f6b8",
        ),
        (
            "kGbPrepareShader",
            "rr_gbuffer_prepare",
            ShaderId::RrGbufferPrepare,
            "cca5316a85d87de6510dfcdc954947b3648f04e5a7d26ff56c1992942cb1a3e8",
            "44eb7d598cea710202b1a261cd0bdda6a7f31c84ad1a04db6b366d12a2c4fc26",
        ),
        (
            "kGbResolveShader",
            "rr_gbuffer_resolve",
            ShaderId::RrGbufferResolve,
            "3fa7b8d4b6dcc46e0022cfc0554d84aefdc1d4ebd50ce6b0ff4e0d867bb53c59",
            "3a8301e601865f960403bb75b36a0288cdebc8f7e967fee3538e68b3fa86633d",
        ),
    ];
    for (symbol, slug, id, cpp_sha, rust_sha) in rr {
        let literal = cpp_raw_literal("native/src/fsr_ray_regeneration.cpp", symbol);
        assert_eq!(sha(&literal), cpp_sha, "{slug}: C++ literal moved");
        let expected = literal.replace("void main(", "void CSMain(");
        assert_eq!(
            normalize_newlines(&read(&format!("renderer/crates/shaders/hlsl/{slug}.hlsl"))),
            normalize_newlines(&expected),
            "{slug}: authored HLSL drifted from the frozen literal"
        );
        assert_eq!(
            source_sha256(id),
            rust_sha,
            "{slug}: update the pin deliberately"
        );
        assert_eq!(target(id).as_str(), "cs_6_0");
        assert_eq!(entry(id).names, &["CSMain"]);
    }

    // Capture MV: code-identical port with translated comments; catalogued as ShaderId::MvCs.
    let mv_cpp = cpp_raw_literal("native/src/ngx_dlss_render.cpp", "kMvShader");
    assert_eq!(
        sha(&mv_cpp),
        "54efb15a2982dbaa0678c69f26ffc0b5b7554658acd1d743455778dc9cdaf063"
    );
    let mv = authored(ShaderId::MvCs);
    assert_eq!(
        mv.source_path,
        "renderer/crates/shaders/hlsl/ffx/mv_cs.hlsl"
    );
    assert_eq!(
        source_sha256(ShaderId::MvCs),
        "f990af68f267ee9d1ffb909d094afc0883036d0ef17976331006536072f7023a"
    );
    assert_eq!(
        code_lines(mv.source),
        code_lines(&mv_cpp),
        "MvCs: the Rust port must stay code-identical to kMvShader"
    );
    assert_eq!(target(ShaderId::MvCs).as_str(), "cs_6_0");
    assert_eq!(entry(ShaderId::MvCs).names, &["main"]);
    assert_eq!(compile_path(ShaderId::MvCs).as_str(), "build-time-dxc");
    assert!(
        !PENDING_SHADERS.iter().any(|shader| shader.slug == "mv_cs"),
        "mv_cs is authored now; the pending row must be retired"
    );

    // G-buffer / hand denoiser: deliberate rewrites (documented in the catalog notes), so the
    // C++ literal remains the oracle reference in PENDING_SHADERS while the Rust source is the
    // authored row. Pin both sides so an accidental copy or silent rewrite is visible.
    let hand_cbuffer = cpp_raw_literal("native/src/rt_hand_denoise.cpp", "kCbuffer");
    assert_eq!(
        sha(&cpp_raw_literal("native/src/rt_gbuffer.cpp", "kGbufShader")),
        "271b29b1eef41b36c7405e0a7416afbbb788da5c83adff03058185f2449247c6"
    );
    assert_eq!(
        source_sha256(ShaderId::RtGbuffer),
        "6be3a3a77c9c5b79f660b32b8c8a84c51e79ed358c086f7dc6dfea7b9a6cfd3c"
    );
    assert_ne!(
        normalize_newlines(source(ShaderId::RtGbuffer)),
        normalize_newlines(&cpp_raw_literal("native/src/rt_gbuffer.cpp", "kGbufShader")),
        "RtGbuffer is a documented rewrite, not a verbatim extraction"
    );
    let hand_spatial = cpp_raw_literal("native/src/rt_hand_denoise.cpp", "kSpatialShader");
    assert_eq!(
        sha(&(hand_cbuffer.clone() + hand_spatial.as_str())),
        "01eef108a18d8df84080f429e157cd8ea3e9bac4f78ad423d2114d1b6bbea954"
    );
    assert_eq!(
        source_sha256(ShaderId::HandDenoiseSpatial),
        "dda5c43e90849105a5cd02f6f7c49b0260c83037c256ff2763fe3fd9e4cba946"
    );
    let hand_temporal = cpp_raw_literal("native/src/rt_hand_denoise.cpp", "kTemporalShader");
    assert_eq!(
        sha(&(hand_cbuffer.clone() + hand_temporal.as_str())),
        "7f9ad7dada7f89955cd48c76e8327a99d75ae36d5fb4c0bd1dc5ccd93395762a"
    );
    assert_eq!(
        source_sha256(ShaderId::HandDenoiseTemporal),
        "41ff80f34a8f1b3f5244e075f12fc24b8178af50722727b2b59b32ed6bcf1952"
    );
    for (slug, id, has_cbuffer_prefix) in [
        ("rt_gbuffer_cs", ShaderId::RtGbuffer, false),
        (
            "rt_hand_denoise_spatial_cs",
            ShaderId::HandDenoiseSpatial,
            true,
        ),
        (
            "rt_hand_denoise_temporal_cs",
            ShaderId::HandDenoiseTemporal,
            true,
        ),
    ] {
        let row = pending(slug);
        if has_cbuffer_prefix {
            assert!(
                row.definition.contains("kCbuffer"),
                "{slug}: the hand-denoiser rows must name the shared cbuffer prefix"
            );
        }
        assert_eq!(row.compile_path.as_str(), "d3dcompile");
        assert_ne!(
            normalize_newlines(source(id)),
            normalize_newlines(&cpp_raw_literal(
                row.source_of_truth,
                row.definition.split(" (").next().unwrap_or_default()
            )),
            "{slug}: the pending row is the oracle reference, not the authored text"
        );
    }
}

#[test]
fn blit_family_parity_is_pinned() {
    let blit_symbols = [
        "kBlitVS",
        "kBlitPS",
        "kBlitSharpenPS",
        "kBlitHudPS",
        "kHdrPrelude",
        "kBlitHdrBody",
        "kBlitHdrSharpenBody",
        "kBlitHdrHudBody",
        "kFrameGenPS",
        "kFrameGenHdrPS",
    ];
    let header = read("native/src/dx12_blit_shaders.h");
    for symbol in blit_symbols {
        assert!(header.contains(symbol), "dx12_blit_shaders.h lost {symbol}");
    }
    assert_eq!(
        cpp_blit_literal("kBlitPS"),
        cpp_blit_literal("kBlitHudPS"),
        "kBlitHudPS is character-identical to kBlitPS in the oracle"
    );

    // Six ported bodies are byte-identical to the Rust inline copies in blit.rs.
    let pairs = [
        ("FULLSCREEN_PS", "kBlitPS"),
        ("SHARPEN_PS", "kBlitSharpenPS"),
        ("HDR_PRELUDE", "kHdrPrelude"),
        ("HDR_PS", "kBlitHdrBody"),
        ("HDR_SHARPEN_PS", "kBlitHdrSharpenBody"),
        ("HDR_HUD_PS", "kBlitHdrHudBody"),
    ];
    for (rust, cpp) in pairs {
        assert_eq!(
            rust_blit_literal(rust),
            cpp_blit_literal(cpp),
            "blit::{rust} drifted from dx12_blit_shaders.h::{cpp}"
        );
    }
    // The vertex shader is deliberately different: the port draws a fullscreen triangle from
    // SV_VertexID (no vertex buffer) where the oracle consumes a POSITION/TEXCOORD quad.
    let rust_vs = rust_blit_literal("FULLSCREEN_VS");
    let cpp_vs = cpp_blit_literal("kBlitVS");
    assert_ne!(rust_vs, cpp_vs);
    assert!(rust_vs.contains("SV_VertexID"));
    assert!(!cpp_vs.contains("SV_VertexID"));

    let expected_blit_pending = [
        "blit_vs",
        "blit_ps",
        "blit_sharpen_ps",
        "blit_hud_ps",
        "blit_hdr_ps",
        "blit_hdr_sharpen_ps",
        "blit_hdr_hud_ps",
        "framegen_ps",
        "framegen_hdr_ps",
    ];
    for slug in expected_blit_pending {
        assert_eq!(
            pending(slug).source_of_truth,
            "native/src/dx12_blit_shaders.h"
        );
    }
    // Every literal is named by at least one pending row, including the shared HDR prelude.
    let mut named = BTreeSet::new();
    for row in PENDING_SHADERS {
        for symbol in row
            .definition
            .split(" (")
            .next()
            .unwrap_or_default()
            .split(" + ")
        {
            named.insert(symbol.to_owned());
        }
    }
    for symbol in blit_symbols {
        assert!(
            named.contains(symbol),
            "{symbol} is not named by a pending row"
        );
    }
    // The two legacy frame-generation shaders are still C++-only: the port has no equivalent.
    let blit_rs = read("renderer/crates/native/src/blit.rs");
    assert!(!blit_rs.contains("PqToLinear1"));
    assert!(!blit_rs.contains("kFrameGen"));
}

#[test]
fn embedded_dxil_blobs_are_catalogued_as_pending() {
    let mut blobs = BTreeSet::new();
    for entry in std::fs::read_dir(repo_root().join("native/src")).expect("native/src") {
        let path = entry.expect("dir entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.ends_with("_bytes.h") {
            blobs.insert(format!("native/src/{name}"));
        }
    }
    assert_eq!(
        blobs,
        BTreeSet::from([
            "native/src/dxr_demo_bytes.h".to_owned(),
            "native/src/dxr_shader_bytes.h".to_owned(),
            "native/src/rt_shadow_bytes.h".to_owned(),
        ])
    );
    let expected = [
        (
            "rt_shadow_fallback_lib",
            "native/src/rt_shadow_bytes.h",
            "g_rtShadowLib",
        ),
        (
            "dxr_smoke_lib",
            "native/src/dxr_shader_bytes.h",
            "g_dxrSmokeLib",
        ),
        (
            "dxr_demo_lib",
            "native/src/dxr_demo_bytes.h",
            "g_dxrDemoLib",
        ),
    ];
    for (slug, path, symbol) in expected {
        let row = pending(slug);
        assert_eq!(row.source_of_truth, path);
        assert_eq!(row.compile_path, CompilePath::EmbeddedDxil);
        assert!(
            read(path).contains(symbol),
            "{path} no longer defines {symbol}"
        );
    }
    assert_eq!(
        PENDING_SHADERS
            .iter()
            .filter(|shader| shader.compile_path == CompilePath::EmbeddedDxil)
            .count(),
        3
    );
}

#[test]
fn pending_categories_and_source_only_are_pinned() {
    assert!(
        ALL_SHADERS
            .iter()
            .all(|shader| shader.compile_path != CompilePath::SourceOnly),
        "SourceOnly is reserved but no catalogued shader may use it"
    );
    assert!(
        PENDING_SHADERS
            .iter()
            .all(|shader| shader.compile_path != CompilePath::SourceOnly)
    );
    assert_eq!(ALL_SHADERS.len(), 13);
    assert_eq!(PENDING_SHADERS.len(), 15);
    let runtime = PENDING_SHADERS
        .iter()
        .filter(|shader| shader.compile_path == CompilePath::RuntimeD3DCompile)
        .count();
    let embedded = PENDING_SHADERS
        .iter()
        .filter(|shader| shader.compile_path == CompilePath::EmbeddedDxil)
        .count();
    assert_eq!(
        (runtime, embedded),
        (12, 3),
        "9 blit/framegen + 3 inline compute, plus 3 embedded DXIL"
    );
    let by_source: BTreeMap<&str, usize> =
        PENDING_SHADERS
            .iter()
            .fold(BTreeMap::new(), |mut map, shader| {
                *map.entry(shader.source_of_truth).or_default() += 1;
                map
            });
    assert_eq!(
        by_source,
        BTreeMap::from([
            ("native/src/dx12_blit_shaders.h", 9),
            ("native/src/dxr_demo_bytes.h", 1),
            ("native/src/dxr_shader_bytes.h", 1),
            ("native/src/rt_gbuffer.cpp", 1),
            ("native/src/rt_hand_denoise.cpp", 2),
            ("native/src/rt_shadow_bytes.h", 1),
        ])
    );
}

#[test]
fn no_uncatalogued_hlsl_lives_in_the_renderer() {
    fn walk(directory: &Path, out: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(directory).expect("read renderer dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                let name = path.file_name().and_then(|name| name.to_str());
                if matches!(name, Some("target" | ".tmp" | "out")) {
                    continue;
                }
                walk(&path, out);
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("hlsl") {
                out.insert(
                    path.strip_prefix(repo_root())
                        .expect("relative")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut files = BTreeSet::new();
    walk(&repo_root().join("renderer"), &mut files);
    let catalogued: BTreeSet<&str> = ALL_SHADERS
        .iter()
        .map(|shader| shader.source_path)
        .collect();
    for file in &files {
        assert!(
            catalogued.contains(file.as_str()),
            "{file} exists in the renderer but has no ALL_SHADERS row"
        );
    }
    let renderer_catalogued = catalogued
        .iter()
        .filter(|path| path.starts_with("renderer/"))
        .count();
    assert_eq!(files.len(), renderer_catalogued);
}

#[test]
fn baked_artifacts_match_the_catalog_plan() {
    if baked_dxc().is_empty() {
        assert!(baked_artifacts().is_empty());
        return;
    }
    let mut expected = BTreeSet::new();
    let mut build_time_sources = 0usize;
    for shader in ALL_SHADERS {
        if shader.compile_path != CompilePath::BuildTimeDxc {
            continue;
        }
        build_time_sources += 1;
        match shader.entry.kind {
            EntryKind::Library => {
                expected.insert((shader.id, String::new()));
            }
            EntryKind::PerEntry => {
                for name in shader.entry.names {
                    expected.insert((shader.id, (*name).to_owned()));
                }
            }
        }
    }
    let actual: BTreeSet<(ShaderId, String)> = baked_artifacts()
        .iter()
        .map(|artifact| (artifact.shader, artifact.entry.to_owned()))
        .collect();
    assert_eq!(actual, expected, "artifact table drifted from ALL_SHADERS");
    assert_eq!(baked_artifacts().len(), build_time_sources + 6);
    for artifact in baked_artifacts() {
        assert_eq!(
            artifact.target,
            target(artifact.shader).as_str(),
            "{}: compiled profile drifted",
            artifact.shader.slug()
        );
        assert_eq!(
            artifact.source_fnv1a64,
            hash(artifact.shader),
            "{}: compiled source drifted from the catalog",
            artifact.shader.slug()
        );
        let expected_defines: Vec<String> =
            redstone_shaders::artifacts::runtime_defines(artifact.shader, artifact.sun_cone);
        let actual_defines: Vec<String> = artifact
            .defines
            .iter()
            .map(|define| (*define).to_owned())
            .collect();
        assert_eq!(
            actual_defines,
            expected_defines,
            "{}: artifact define set drifted",
            artifact.shader.slug()
        );
        assert!(
            artifact.bytes.starts_with(b"DXBC") && !artifact.bytes.is_empty(),
            "{}: not a DXIL container",
            artifact.shader.slug()
        );
        assert!(
            !artifact.dxc.is_empty(),
            "{}: no compiler provenance",
            artifact.shader.slug()
        );
    }
    for shader in ALL_SHADERS {
        if shader.compile_path == CompilePath::BuildTimeDxc {
            assert!(
                baked_artifacts()
                    .iter()
                    .any(|artifact| artifact.shader == shader.id),
                "{}: build-time catalog row has no artifact",
                shader.id.slug()
            );
        }
    }
}
