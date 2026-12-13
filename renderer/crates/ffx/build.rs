//! Build the single C++ SEH shim for `ffxDispatch` and the shared capture MV compute shader.
//!
//! Rust cannot express `__try/__except`; the AMD provider can raise an access violation inside
//! D3D12Core when it is handed an invalid resource. `shim/ffx_guard.cpp` is the only foreign
//! code in this crate and exists so a bad dispatch disables FSR4 instead of killing the client
//! (`renderer/docs/PORTING-MANIFEST-ffx.md` §7, §14).

fn main() {
    println!("cargo:rerun-if-changed=shim/ffx_guard.cpp");
    println!("cargo:rerun-if-changed=shaders/mv_cs.hlsl");
    println!("cargo:rerun-if-env-changed=DX12_DXC_EXE");
    println!("cargo:rerun-if-env-changed=DX12_DXC_DIR");
    compile_mv_shader();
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

/// Compile the capture MV shader to DXIL when `dxc.exe` is available.
///
/// A missing DXC is not a build failure: `mv_cs.dxil` is empty and
/// `capture::FrameCapture` reports `CaptureError::ShaderUnavailable`, leaving the bilinear path
/// active. A DXC that is present but rejects the shader is a hard error.
fn compile_mv_shader() {
    let manifest =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let source = manifest.join("shaders").join("mv_cs.hlsl");
    let output = out_dir.join("mv_cs.dxil");

    let Some(dxc) = discover_dxc(&manifest) else {
        std::fs::write(&output, []).expect("write empty mv_cs.dxil");
        println!(
            "cargo:warning=redstone-ffx: dxc.exe not found; the shared capture MV shader is \
             unavailable and FSR4 capture will report CaptureError::ShaderUnavailable"
        );
        return;
    };
    let result = std::process::Command::new(&dxc)
        .args(["-T", "cs_6_0", "-E", "main", "-O3", "-HV", "2018", "-Fo"])
        .arg(&output)
        .arg(&source)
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
    let bytes = std::fs::read(&output).expect("read mv_cs.dxil");
    assert!(
        bytes.starts_with(b"DXBC"),
        "dxc output for {} is not a DXIL container",
        source.display()
    );
}

fn discover_dxc(manifest: &std::path::Path) -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("DX12_DXC_EXE").map(std::path::PathBuf::from) {
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(dir) = std::env::var_os("DX12_DXC_DIR").map(std::path::PathBuf::from) {
        let candidate = dir.join("dxc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    // renderer/crates/ffx -> renderer/crates -> renderer -> repo root.
    let repo = manifest.ancestors().nth(3)?.to_path_buf();
    let candidate = repo
        .join("tools")
        .join("dxc")
        .join("bin")
        .join("x64")
        .join("dxc.exe");
    if candidate.is_file() {
        return Some(candidate);
    }
    if let Some(root) = std::env::var_os("ProgramFiles(x86)")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .map(std::path::PathBuf::from)
    {
        let bin = root.join("Windows Kits").join("10").join("bin");
        if let Ok(entries) = std::fs::read_dir(&bin) {
            let mut versions: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
            versions.sort();
            versions.reverse();
            for version in versions {
                let candidate = version.join("x64").join("dxc.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    std::process::Command::new("dxc.exe")
        .arg("--version")
        .output()
        .ok()
        .map(|_| std::path::PathBuf::from("dxc.exe"))
}
