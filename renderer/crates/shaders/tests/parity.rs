//! Shader-parity audit (2026-12-14): C++ oracle tree vs Rust catalog/artifacts.
//!
//! The catalog's own tests pin the public API. This file pins the **mapping** the catalog
//! claims, so a C++ literal/source/blob that has no Rust counterpart, a generated header
//! whose recording disagrees with its body, or a build-time artifact compiled for the
//! wrong profile/entry/source fails without a GPU, a running client or a hand-run audit.
//!
//! Categories:
//! * authored `.hlsl` files in `native/shaders/` -> [`ALL_SHADERS`];
//! * inline `const char* k... = R"(...)` literals -> authored (verbatim or documented port) or a
//!   `PENDING_SHADERS` row carrying a re-derivable content pin;
//! * the blit/HDR/CAS/HUD/frame-generation literals in `dx12_blit_shaders.h` -> nine authored
//!   rows whose text is byte-identical to the oracle translation unit (the fullscreen-triangle VS
//!   is the one intentional difference);
//! * checked-in DXIL blobs (`*_bytes.h`) -> pending `EmbeddedDxil` rows with decoded-byte pins;
//! * build-time `BakedArtifact` rows -> catalog `ShaderId`/target/entry/defines/source hash.
//!
//! Evidence and the remaining gaps are in
//! `renderer/docs/SHADER-PARITY-AUDIT-2026-12-14.md`.
//!
//! The frozen tree is not part of the working copy after the W7 cutover, so the
//! oracle-dependent tests below read it from a tag checkout and **skip with a printed
//! note** when none is configured:
//!
//! ```powershell
//! git worktree add ..\cpp-oracle cpp-reference-2026-12-13
//! $env:REDSTONE_CPP_ORACLE_ROOT = (Resolve-Path ..\cpp-oracle).Path
//! cargo test -p redstone-shaders
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use redstone_shaders::{
    ALL_SHADERS, CompilePath, EntryKind, HeaderSync, PENDING_SHADERS, PendingDisposition,
    PendingPin, ShaderId, baked_artifacts, baked_dxc, compile_path, descriptor, entry, hash,
    normalize_newlines, oracle_header_sync, sha256_hex, source, source_sha256, target,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("crate lives at renderer/crates/shaders")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let base = if relative.starts_with("native/") {
        oracle_root().unwrap_or_else(|| {
            panic!(
                "{relative} needs the frozen C++ tree: set REDSTONE_CPP_ORACLE_ROOT \
                 to a cpp-reference-2026-12-13 checkout"
            )
        })
    } else {
        repo_root()
    };
    let path = base.join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// Root of a checkout that still has the frozen C++ tree, if one is available.
///
/// `REDSTONE_CPP_ORACLE_ROOT` wins; otherwise the current checkout is used when its
/// `native/` directory still exists (pre-W7 branches and tag worktrees).
fn oracle_root() -> Option<PathBuf> {
    let root = std::env::var_os("REDSTONE_CPP_ORACLE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(repo_root);
    root.join("native").is_dir().then_some(root)
}

/// Skip the calling test, loudly, when no frozen C++ oracle checkout is available.
fn skip_without_oracle(what: &str) -> bool {
    if oracle_root().is_some() {
        return false;
    }
    eprintln!(
        "{what}: skipped - frozen C++ oracle tree absent \
         (set REDSTONE_CPP_ORACLE_ROOT to a cpp-reference-2026-12-13 checkout)"
    );
    true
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

/// Every `inline constexpr char NAME[] =` symbol in `dx12_blit_shaders.h`.
fn cpp_blit_symbols() -> BTreeSet<String> {
    let text = read("native/src/dx12_blit_shaders.h");
    let mut symbols = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("inline constexpr char ") else {
            continue;
        };
        let Some(symbol) = rest.split('[').next() else {
            continue;
        };
        if rest.contains("[] =") && !symbol.is_empty() {
            symbols.insert(symbol.to_owned());
        }
    }
    symbols
}

/// The decoded bytes of `const unsigned char NAME[] = { 0x.., ... };` in a `*_bytes.h` header.
///
/// This is a pure parse of the committed array: the pin a `PendingShader` records is what a
/// rebuild would have to reproduce, so the test must read the bytes, not trust the header.
fn cpp_byte_array(relative: &str, symbol: &str) -> Vec<u8> {
    let text = read(relative);
    let marker = format!("const unsigned char {symbol}[] = {{");
    let start = text
        .find(&marker)
        .unwrap_or_else(|| panic!("{relative} has no {symbol} byte array"))
        + marker.len();
    let end = text[start..]
        .find("};")
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("{relative}: {symbol} array is unterminated"));
    let mut bytes = Vec::new();
    for token in text[start..end].split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let hex = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or_else(|| panic!("{relative}: {symbol} has a non-hex byte {token:?}"));
        bytes.push(
            u8::from_str_radix(hex, 16)
                .unwrap_or_else(|error| panic!("{relative}: {symbol} byte {token:?}: {error}")),
        );
    }
    bytes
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
    if skip_without_oracle("every_native_hlsl_source_is_catalogued") {
        return;
    }
    let mut native_hlsl = BTreeSet::new();
    let oracle = oracle_root().expect("skip_without_oracle guards this test");
    for entry in std::fs::read_dir(oracle.join("native/shaders")).expect("native/shaders") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("hlsl") {
            native_hlsl.insert(format!(
                "native/shaders/{}",
                path.file_name().expect("file name").to_string_lossy()
            ));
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
        // W7 moved the last three authored sources into the catalog crate. The provenance
        // link is now the crate-local row whose embedded text must equal the frozen bytes.
        let file = relative.rsplit('/').next().expect("hlsl file name");
        let local = format!("renderer/crates/shaders/hlsl/{file}");
        let shader = ALL_SHADERS
            .iter()
            .find(|shader| shader.source_path == local)
            .unwrap_or_else(|| panic!("{relative} has no catalog row at {local}"));
        assert_eq!(
            normalize_newlines(&read(relative)),
            normalize_newlines(shader.source),
            "{relative}: the catalog's embedded text is not byte-identical to the frozen source"
        );
    }
    // The harness-only diagnostic raygen is deliberately not part of the shipped catalog.
    assert!(read("native/tests/debug_probe.hlsl").contains("RayGen"));
}

#[test]
fn generated_headers_match_their_recorded_hashes() {
    if skip_without_oracle("generated_headers_match_their_recorded_hashes") {
        return;
    }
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
    let oracle = oracle_root().expect("skip_without_oracle guards this test");
    for entry in std::fs::read_dir(oracle.join("native/src")).expect("native/src") {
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
    if skip_without_oracle("inline_cpp_literals_are_accounted_for") {
        return;
    }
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

    // Ray Regeneration: `rr_prepare` stays a verbatim extraction (the only change is the
    // compute entry rename `main` -> `CSMain`).
    let (symbol, slug, id, cpp_sha, rust_sha) = (
        "kPrepareShader",
        "rr_prepare",
        ShaderId::RrPrepare,
        "360404a8aa656d9a9c8fe80648da2ea54029840964d09ef7989eb916f1b1fa67",
        "8ea9474497eeab0827edef01059a1be0119e48cb8d720d7af25a00a97730f6b8",
    );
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

    // The direct-diffuse pair is a deliberate 2026-12-14 rewrite gated by the
    // `DX12_RT_COMPOSITE` opt-in word (`gPad.x`): default-off keeps the old
    // albedo-modulated signal/expected model, opt-in selects the unmodulated
    // DIRECT_DIFFUSE contract (AMD `denoising.md` 5.1.1). The frozen C++ literal
    // stays the pinned oracle reference; the authored text must diverge on
    // purpose, not silently drift.
    for (symbol, slug, id, cpp_sha, rust_sha) in [
        (
            "kGbPrepareShader",
            "rr_gbuffer_prepare",
            ShaderId::RrGbufferPrepare,
            "cca5316a85d87de6510dfcdc954947b3648f04e5a7d26ff56c1992942cb1a3e8",
            "ee21a7ef733092020291945f3b33627c8fe6857a1e642cd19d6ac6123fa67d76",
        ),
        (
            "kGbResolveShader",
            "rr_gbuffer_resolve",
            ShaderId::RrGbufferResolve,
            "3fa7b8d4b6dcc46e0022cfc0554d84aefdc1d4ebd50ce6b0ff4e0d867bb53c59",
            "6db26a42567a1108ceaef048bf4af8f401dfbd060aef6aad722da0c06ded8243",
        ),
    ] {
        let literal = cpp_raw_literal("native/src/fsr_ray_regeneration.cpp", symbol);
        assert_eq!(sha(&literal), cpp_sha, "{slug}: C++ literal moved");
        let raw = read(&format!("renderer/crates/shaders/hlsl/{slug}.hlsl"));
        let authored = normalize_newlines(&raw).into_owned();
        assert_ne!(
            authored,
            normalize_newlines(&literal.replace("void main(", "void CSMain(")).into_owned(),
            "{slug}: the direct-diffuse contract rewrite must stay deliberate"
        );
        assert_eq!(
            source_sha256(id),
            rust_sha,
            "{slug}: update the pin deliberately"
        );
        assert_eq!(target(id).as_str(), "cs_6_0");
        assert_eq!(entry(id).names, &["CSMain"]);
        // The frozen literal keeps the old albedo-modulated model; the authored pair keeps
        // that branch for default-off and adds the opt-in unmodulated branch.
        if slug == "rr_gbuffer_prepare" {
            assert!(
                literal.contains("uRad[px] = float4(albedo * L, 1.0);"),
                "the oracle prepare lost its albedo modulation"
            );
            assert!(
                authored.contains("uRad[px] = float4(albedo * L, 1.0);"),
                "{slug}: default-off branch must stay the albedo-modulated signal"
            );
            assert!(
                authored.contains("uRad[px] = float4(L, 1.0);"),
                "{slug}: opt-in branch must be the unmodulated radiance"
            );
        } else {
            assert!(
                literal.contains("expected = (albedo.r + albedo.g + albedo.b) * ndl * gSun.w;"),
                "the oracle resolve lost its albedo division"
            );
            assert!(
                authored.contains("expected = (albedo.r + albedo.g + albedo.b) * ndl * gSun.w;"),
                "{slug}: default-off branch must stay the albedo-modulated model"
            );
            assert!(
                authored.contains("expected = 3.0 * ndl * gSun.w;"),
                "{slug}: opt-in branch must be the albedo-free model"
            );
            assert!(
                authored.contains("expected = refL.r + refL.g + refL.b;"),
                "{slug}"
            );
        }
        assert!(authored.contains("if (gPad.x > 0.5)"), "{slug}");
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
    // authored row. The pending row's `PendingPin::CppText` is re-derived here, so a moved
    // literal fails the test instead of silently unpinning the reference, and the authored
    // SHA-256 pins make a silent rewrite visible.
    let hand_cbuffer = cpp_raw_literal("native/src/rt_hand_denoise.cpp", "kCbuffer");
    let gbuf_literal = cpp_raw_literal("native/src/rt_gbuffer.cpp", "kGbufShader");
    assert_eq!(
        source_sha256(ShaderId::RtGbuffer),
        // 2026-12-14 (swarm/rt-depth, opt-in default off): the G-buffer carries the `t10`
        // surface-class mask (opt-in `DX12_RT_SURFACE_CLASS=1`; the 3e-4 depth rule is the
        // default and fail-open fallback), true view-space depth, and an opt-in previous-frame
        // depth (`DX12_RT_PREV_DEPTH=1`: previous W row + CPU camera delta); 60-DWORD block.
        // 2026-12-14 (swarm/res-rt-options): material types are AMD's normalized id/3
        // (water 2/3, foliage 1/3 via the LabPBR leaves flag, unknown 0) only when
        // `DX12_RT_COMPOSITE=1`; default-off keeps the raw water id 2.0 / opaque 0.
        "8a257c380389120923878c8d159c01b11c358eb13e45eaab93a9dc88951393b7"
    );
    assert_ne!(
        normalize_newlines(source(ShaderId::RtGbuffer)),
        normalize_newlines(&gbuf_literal),
        "RtGbuffer is a documented rewrite, not a verbatim extraction"
    );
    assert_eq!(
        pending("rt_gbuffer_cs").pin.sha256(),
        sha(&gbuf_literal),
        "the rt_gbuffer_cs pin no longer matches the frozen kGbufShader literal"
    );
    let hand_spatial = cpp_raw_literal("native/src/rt_hand_denoise.cpp", "kSpatialShader");
    assert_eq!(
        source_sha256(ShaderId::HandDenoiseSpatial),
        "dda5c43e90849105a5cd02f6f7c49b0260c83037c256ff2763fe3fd9e4cba946"
    );
    assert_eq!(
        pending("rt_hand_denoise_spatial_cs").pin.sha256(),
        sha(&(hand_cbuffer.clone() + hand_spatial.as_str())),
        "the spatial pin no longer matches kCbuffer + kSpatialShader"
    );
    let hand_temporal = cpp_raw_literal("native/src/rt_hand_denoise.cpp", "kTemporalShader");
    assert_eq!(
        source_sha256(ShaderId::HandDenoiseTemporal),
        "41ff80f34a8f1b3f5244e075f12fc24b8178af50722727b2b59b32ed6bcf1952"
    );
    assert_eq!(
        pending("rt_hand_denoise_temporal_cs").pin.sha256(),
        sha(&(hand_cbuffer.clone() + hand_temporal.as_str())),
        "the temporal pin no longer matches kCbuffer + kTemporalShader"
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
        assert_eq!(
            row.disposition,
            PendingDisposition::AuthoredRewrite { authored: id },
            "{slug}: the pending row must name the authored rewrite that owns the stage"
        );
        assert!(matches!(row.pin, PendingPin::CppText { .. }), "{slug}");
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
fn blit_family_is_extracted_byte_for_byte() {
    if skip_without_oracle("blit_family_is_extracted_byte_for_byte") {
        return;
    }
    // The 2026-12-14 follow-up: every literal in dx12_blit_shaders.h has an authored row. The
    // oracle compiles a prefix + body pair for the HDR variants, so the catalog embeds the exact
    // *translation unit* it compiles, not the two literals separately.
    let prelude = cpp_blit_literal("kHdrPrelude");
    let expected: [(&str, ShaderId, String); 8] = [
        ("kBlitPS", ShaderId::BlitPs, cpp_blit_literal("kBlitPS")),
        (
            "kBlitHudPS",
            ShaderId::BlitHudPs,
            cpp_blit_literal("kBlitHudPS"),
        ),
        (
            "kBlitSharpenPS",
            ShaderId::BlitSharpenPs,
            cpp_blit_literal("kBlitSharpenPS"),
        ),
        (
            "kBlitHdrBody",
            ShaderId::BlitHdrPs,
            format!("{prelude}{}", cpp_blit_literal("kBlitHdrBody")),
        ),
        (
            "kBlitHdrSharpenBody",
            ShaderId::BlitHdrSharpenPs,
            format!("{prelude}{}", cpp_blit_literal("kBlitHdrSharpenBody")),
        ),
        (
            "kBlitHdrHudBody",
            ShaderId::BlitHdrHudPs,
            format!("{prelude}{}", cpp_blit_literal("kBlitHdrHudBody")),
        ),
        (
            "kFrameGenPS",
            ShaderId::FrameGenPs,
            cpp_blit_literal("kFrameGenPS"),
        ),
        (
            "kFrameGenHdrPS",
            ShaderId::FrameGenHdrPs,
            cpp_blit_literal("kFrameGenHdrPS"),
        ),
    ];
    for (symbol, id, oracle_text) in expected {
        assert_eq!(
            normalize_newlines(source(id)),
            normalize_newlines(&oracle_text),
            "{symbol} -> {}: the authored HLSL is not the text the oracle compiles",
            id.slug()
        );
        assert_eq!(
            descriptor(id).source_path,
            format!("renderer/crates/shaders/hlsl/{}.hlsl", id.slug())
        );
        let profile = if id == ShaderId::BlitVs {
            "vs_5_1"
        } else {
            "ps_5_1"
        };
        assert_eq!(target(id).as_str(), profile, "{}", id.slug());
        assert_eq!(compile_path(id), CompilePath::RuntimeD3DCompile);
        assert_eq!(entry(id).names, &["main"]);
        assert_eq!(descriptor(id).flags, &["-E main"] as &[&str]);
        // DXC has no SM 5.1 target, so these rows must never produce a DXIL artifact.
        assert!(
            baked_artifacts()
                .iter()
                .all(|artifact| artifact.shader != id),
            "{}: a DXBC row appeared in the build-time DXIL table",
            id.slug()
        );
        assert!(
            descriptor(id).cpp_header.is_none(),
            "{}: the present family has no generated C++ header",
            id.slug()
        );
    }
    // The oracle's kBlitHudPS is character-identical to kBlitPS; the catalog keeps one authored
    // file per C++ symbol and pins the equality so a divergence in either fails.
    assert_eq!(source(ShaderId::BlitHudPs), source(ShaderId::BlitPs));
    // The three HDR rows embed prelude + body, so each starts with the prelude's first line.
    for id in [
        ShaderId::BlitHdrPs,
        ShaderId::BlitHdrSharpenPs,
        ShaderId::BlitHdrHudPs,
    ] {
        assert!(
            normalize_newlines(source(id)).starts_with(&prelude),
            "{}",
            id.slug()
        );
    }

    // The vertex shader is deliberately different: the port draws a fullscreen triangle from
    // SV_VertexID (no vertex buffer) where the oracle consumes a POSITION/TEXCOORD quad.
    let rust_vs = normalize_newlines(source(ShaderId::BlitVs)).into_owned();
    let cpp_vs = cpp_blit_literal("kBlitVS");
    assert_ne!(rust_vs, cpp_vs);
    assert!(rust_vs.contains("SV_VertexID"));
    assert!(!rust_vs.contains("POSITION"));
    assert!(cpp_vs.contains("POSITION"));
    // Top-left UV orientation, matching the oracle quad's winding (dx12_device.cpp:6416-6421).
    assert!(
        rust_vs.contains("o.pos = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, 0.0f, 1.0f);")
    );

    // The literal inventory is exact: a new literal in the header must be mapped, and a deleted
    // one must not leave a row behind.
    assert_eq!(
        cpp_blit_symbols(),
        BTreeSet::from([
            "kBlitVS".to_owned(),
            "kBlitPS".to_owned(),
            "kBlitSharpenPS".to_owned(),
            "kBlitHudPS".to_owned(),
            "kHdrPrelude".to_owned(),
            "kBlitHdrBody".to_owned(),
            "kBlitHdrSharpenBody".to_owned(),
            "kBlitHdrHudBody".to_owned(),
            "kFrameGenPS".to_owned(),
            "kFrameGenHdrPS".to_owned(),
        ]),
        "the oracle's blit literal inventory moved; map the new literal in the catalog"
    );
    // No blit/framegen row is "pending" any more.
    for slug in [
        "blit_vs",
        "blit_ps",
        "blit_hud_ps",
        "blit_sharpen_ps",
        "blit_hdr_ps",
        "blit_hdr_sharpen_ps",
        "blit_hdr_hud_ps",
        "framegen_ps",
        "framegen_hdr_ps",
    ] {
        assert!(
            !PENDING_SHADERS.iter().any(|row| row.slug == slug),
            "{slug} is authored now; the pending row must be retired"
        );
    }
    // `native/src/blit.rs` consumes the catalog; no HLSL body may remain inline. The doc comments
    // may still name the oracle symbols (the variant table is the mapping contract), so the check
    // is on the production half: no string-chunk composition and no HLSL body text.
    let blit_rs = read("renderer/crates/native/src/blit.rs");
    let production = blit_rs.split("#[cfg(test)]").next().unwrap_or_default();
    assert!(
        !production.contains("concat!("),
        "blit.rs still builds shader text from string chunks"
    );
    for needle in [
        "Texture2D<float4>",
        "cbuffer HdrParams",
        "cbuffer BlitParams",
        "SdrToPq2020",
        "struct VS_OUT",
    ] {
        assert!(
            !production.contains(needle),
            "blit.rs still inlines HLSL: {needle}"
        );
    }
    assert!(production.contains("descriptor(pixel_shader_id(variant))"));
    assert!(production.contains("source(ShaderId::BlitVs)"));
    // The custom frame-generation stage has no Rust consumer at all (C14).
    assert!(!blit_rs.contains("PqToLinear1"));
    assert!(!blit_rs.contains("kFrameGen"));
}

#[test]
fn embedded_dxil_blobs_are_catalogued_and_pinned() {
    if skip_without_oracle("embedded_dxil_blobs_are_catalogued_and_pinned") {
        return;
    }
    let mut blobs = BTreeSet::new();
    let oracle = oracle_root().expect("skip_without_oracle guards this test");
    for entry in std::fs::read_dir(oracle.join("native/src")).expect("native/src") {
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
            PendingDisposition::Dropped {
                superseded_by: ShaderId::RtSunConeShadow,
            },
        ),
        (
            "dxr_smoke_lib",
            "native/src/dxr_shader_bytes.h",
            "g_dxrSmokeLib",
            PendingDisposition::ReplaceOrDrop,
        ),
        (
            "dxr_demo_lib",
            "native/src/dxr_demo_bytes.h",
            "g_dxrDemoLib",
            PendingDisposition::ReplaceOrDrop,
        ),
    ];
    for (slug, path, symbol, disposition) in expected {
        let row = pending(slug);
        assert_eq!(row.source_of_truth, path);
        assert_eq!(row.compile_path, CompilePath::EmbeddedDxil);
        assert_eq!(
            row.disposition, disposition,
            "{slug}: the replace-or-drop decision is part of the contract"
        );
        assert!(
            read(path).contains(symbol),
            "{path} no longer defines {symbol}"
        );
        let header = normalize_newlines(&read(path)).into_owned();
        // The pin is the decoded bytes a rebuild would have to reproduce, taken from the committed
        // array rather than trusted from the catalog row.
        let bytes = cpp_byte_array(path, symbol);
        match row.pin {
            PendingPin::DxilBytes {
                sha256,
                bytes: pinned,
            } => {
                assert_eq!(bytes.len(), pinned, "{slug}: byte-length pin moved");
                assert_eq!(sha256_hex(&bytes), sha256, "{slug}: blob bytes moved");
            }
            other => panic!("{slug}: expected a DxilBytes pin, got {other:?}"),
        }
        // A DXIL library container generated by a compiler, and a captured FXC dump: the header
        // is output, never hand-written HLSL.
        assert!(bytes.starts_with(b"DXBC"), "{slug} is not a DXIL container");
        assert!(
            header.starts_with("#if 0\n; shader hash: "),
            "{path}: unexpected header layout (expected the captured FXC dump banner)"
        );
        // No committed generator: neither embed script names the blob, so the bytes are not
        // reproducible from this tree. That is why the row is replace-or-drop, not an extraction.
        for script in [
            "native/shaders/embed-hlsl.ps1",
            "native/shaders/embed-nrc.ps1",
        ] {
            assert!(
                !read(script).contains(symbol),
                "{script} generates {symbol}; the pending row could be extracted"
            );
        }
    }
    assert_eq!(
        PENDING_SHADERS
            .iter()
            .filter(|shader| shader.compile_path == CompilePath::EmbeddedDxil)
            .count(),
        3
    );
    assert_eq!(
        PENDING_SHADERS
            .iter()
            .filter(|shader| shader.disposition == PendingDisposition::ReplaceOrDrop)
            .count(),
        2,
        "the two DXR diagnostic blobs have no superseding authored row; the shadow fallback does"
    );
}

#[test]
fn pending_categories_and_source_only_are_pinned() {
    if skip_without_oracle("pending_categories_and_source_only_are_pinned") {
        return;
    }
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
    assert_eq!(ALL_SHADERS.len(), 23);
    assert_eq!(
        PENDING_SHADERS.len(),
        6,
        "the 2026-12-14 follow-up retired the nine blit/HDR/CAS/custom-FG rows"
    );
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
        (3, 3),
        "3 authored-rewrite oracle references + 3 embedded DXIL blobs"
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
            ("native/src/dxr_demo_bytes.h", 1),
            ("native/src/dxr_shader_bytes.h", 1),
            ("native/src/rt_gbuffer.cpp", 1),
            ("native/src/rt_hand_denoise.cpp", 2),
            ("native/src/rt_shadow_bytes.h", 1),
        ])
    );
    // Nothing left in the pending tier is an inline blit literal, and every authored row that is
    // DXBC is one of the nine extracted present/frame-generation shaders.
    for row in PENDING_SHADERS {
        assert_ne!(
            row.source_of_truth, "native/src/dx12_blit_shaders.h",
            "{}: the blit family is authored now",
            row.slug
        );
        assert!(!row.pin.sha256().is_empty(), "{}", row.slug);
    }
    assert_eq!(
        ALL_SHADERS
            .iter()
            .filter(|shader| shader.compile_path == CompilePath::RuntimeD3DCompile)
            .count(),
        9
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
