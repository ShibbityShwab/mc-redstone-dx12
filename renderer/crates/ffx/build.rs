//! Build the single C++ SEH shim for `ffxDispatch`.
//!
//! Rust cannot express `__try/__except`; the AMD provider can raise an access violation inside
//! D3D12Core when it is handed an invalid resource. `shim/ffx_guard.cpp` is the only foreign
//! code in this crate and exists so a bad dispatch disables FSR4 instead of killing the client
//! (`renderer/docs/PORTING-MANIFEST-ffx.md` §7, §14).
//!
//! The capture MV compute shader is **not** compiled here: its source and build-time DXIL live
//! in the `redstone-shaders` catalog (`hlsl/ffx/mv_cs.hlsl`), and `capture.rs` looks the artifact
//! up with `find_shader_entry`. One shader, one compile path.
//!
//! Why this one TU is kept instead of a Rust-only boundary (and the CPU-only test that proves it
//! catches a native fault): `docs/FFX-SEH-WAIVER-2026-12-14.md`.

use std::path::PathBuf;

/// The canonical pinned manifest lives in the owner-approved bundle record. Extracting it here
/// (instead of keeping a second JSON copy in the crate) means the doc and the binary cannot
/// drift: editing the manifest re-runs this build script, and a missing/malformed block fails
/// the build.
const PINNED_MANIFEST_DOC: &str = "../../../docs/DLL-BUNDLE-NOTICES.md";
const PINNED_MANIFEST_BEGIN: &str = "<!-- FIDELITYFX-PINNED-MANIFEST-BEGIN -->";
const PINNED_MANIFEST_END: &str = "<!-- FIDELITYFX-PINNED-MANIFEST-END -->";

fn pinned_manifest_json() -> String {
    let doc = PathBuf::from(PINNED_MANIFEST_DOC);
    let text = std::fs::read_to_string(&doc).unwrap_or_else(|error| {
        panic!(
            "cannot read the pinned FidelityFX manifest doc {}: {error}; the canonical pin lives \
             in docs/DLL-BUNDLE-NOTICES.md §8",
            doc.display()
        )
    });
    let start = text
        .find(PINNED_MANIFEST_BEGIN)
        .unwrap_or_else(|| panic!("no {PINNED_MANIFEST_BEGIN} marker in {}", doc.display()));
    let rest = &text[start + PINNED_MANIFEST_BEGIN.len()..];
    let end = rest
        .find(PINNED_MANIFEST_END)
        .unwrap_or_else(|| panic!("no {PINNED_MANIFEST_END} marker in {}", doc.display()));
    let json = rest[..end].trim();
    if !json.starts_with('{') || !json.ends_with('}') {
        panic!(
            "the pinned manifest block in {} is not a JSON object",
            doc.display()
        );
    }
    json.to_owned()
}

fn main() {
    println!("cargo:rerun-if-changed=shim/ffx_guard.cpp");
    println!("cargo:rerun-if-changed={PINNED_MANIFEST_DOC}");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    std::fs::write(
        out.join("fidelityfx-pinned-manifest.json"),
        pinned_manifest_json(),
    )
    .expect("write the extracted FidelityFX pinned manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        // The renderer is Windows-only; keep the crate checkable elsewhere without pretending a
        // SEH guard exists there.
        return;
    }
    cc::Build::new()
        .cpp(true)
        .file("shim/ffx_guard.cpp")
        .warnings(false)
        // The shim is a tiny SEH boundary, not code we debug. Do not add /Z7: on this MSVC
        // toolchain the debug-info path makes c1xx fail to launch (D8050) when cargo is driven
        // outside the release build script, which breaks `cargo clippy`/`cargo test`.
        .debug(false)
        .compile("ffx_guard");
}
