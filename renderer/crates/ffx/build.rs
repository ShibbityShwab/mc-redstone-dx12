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

fn main() {
    println!("cargo:rerun-if-changed=shim/ffx_guard.cpp");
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
