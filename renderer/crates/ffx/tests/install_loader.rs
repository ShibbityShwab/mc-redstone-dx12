//! Install-layout loader tests (no D3D12 device, no GPU, no Minecraft client).
//!
//! These tests exercise the *production* `redstone_ffx::loader` search order against the files a
//! release actually installs. They complement `fsr4_gpu.rs`, which needs an RX 9070 XT and a GPU
//! lease: a release QA run can prove that the five signed DLLs load from the instance's
//! `dx12mod/` directory (or an explicit bundle directory), and that a missing provider produces
//! the typed `FfxError::DllNotFound` instead of a panic.
//!
//! Invocation is scripted by `scripts/qa-install.ps1`, which places a copy of this test binary
//! inside the installed `dx12mod/` directory for the module-directory case. Modes:
//!
//! * `DX12_QA_MODE=module` - no `DX12_*_DLL_DIR` variables; the loader must find all five files
//!   beside the running executable (the installed `dx12_mc.dll` layout).
//! * `DX12_QA_MODE=bundle` - `DX12_QA_BUNDLE_DIR` points at the staged bundle; all five must load
//!   from that directory through the environment candidates.
//! * `DX12_QA_MODE=missing` - `DX12_QA_MISSING_DIR` is an empty directory; loading the upscaler
//!   must return `DllNotFound` naming the file and the environment variables it consulted.
//! * `DX12_QA_MODE=strict` - run from a directory with no FidelityFX DLLs and with the environment
//!   directories pointed at an empty directory; the loader DLL must **not** resolve
//!   `C:\Windows\System32\amd_fidelityfx_dx12.dll` (install QA finding F3). There is no
//!   system-search-path candidate any more, so the retired `DX12_ALLOW_SYSTEM_FFX=1` must not
//!   restore one.
//!
//! The default test (no `--ignored`) needs no signed DLLs and checks the typed-error mechanism
//! with a test-only DLL name so it is deterministic on every machine.

#![allow(unsafe_code)] // std::env::set_var/remove_var are unsafe in edition 2024.

use std::path::{Path, PathBuf};

use redstone_ffx::FfxError;
use redstone_ffx::loader::{DllSpec, LOADER_DLL, Module, UPSCALER_DLL, probe_redstone_dlls};

/// Environment variables the production loader consults. Every test starts from a clean slate so
/// an inherited factory/deploy environment cannot mask the layout under test.
const DLL_ENV_VARS: [&str; 3] = ["DX12_FSR4_DLL_DIR", "DX12_NRC_DLL_DIR", "DX12_FG_DLL_DIR"];

fn clear_dll_environment() {
    for name in DLL_ENV_VARS {
        // SAFETY: integration tests are their own process; these tests run single-threaded (the QA
        // script passes `--test-threads=1`), so no other thread observes the mutation.
        unsafe { std::env::remove_var(name) };
    }
}

fn set_dll_environment(dir: &Path) {
    let value = dir.to_string_lossy().into_owned();
    // SAFETY: see `clear_dll_environment`.
    unsafe {
        std::env::set_var("DX12_FSR4_DLL_DIR", &value);
        std::env::set_var("DX12_NRC_DLL_DIR", &value);
        std::env::set_var("DX12_FG_DLL_DIR", &value);
    }
}

/// Set the retired opt-in. The hardened loader no longer reads it; this exists so the strict QA
/// mode can prove that the old switch cannot resurrect a bare-name/CWD/System32 candidate.
fn set_legacy_system_fallback(allowed: bool) {
    // SAFETY: see `clear_dll_environment`.
    unsafe {
        if allowed {
            std::env::set_var("DX12_ALLOW_SYSTEM_FFX", "1");
        } else {
            std::env::remove_var("DX12_ALLOW_SYSTEM_FFX");
        }
    }
}

fn qa_mode() -> Option<String> {
    std::env::var("DX12_QA_MODE").ok()
}

fn assert_under(expected: &Path, path: &str) -> PathBuf {
    let actual = PathBuf::from(path);
    assert!(
        actual.starts_with(expected),
        "loader resolved '{}' but the install layout is '{}'",
        actual.display(),
        expected.display()
    );
    actual
}

/// The five signed DLLs must all resolve through the production search order, and every resolved
/// path must be the install directory rather than a `System32`/driver copy.
#[test]
#[ignore = "QA: needs the signed AMD DLLs; run through scripts/qa-install.ps1"]
fn bundled_redstone_dlls_load_from_the_install_directory() {
    let Some(mode) = qa_mode() else {
        println!("[install-qa] skipped: DX12_QA_MODE is not set");
        return;
    };
    if mode != "module" && mode != "bundle" {
        println!("[install-qa] skipped: DX12_QA_MODE={mode} is not module/bundle");
        return;
    }
    let expected = match mode.as_str() {
        "module" => {
            clear_dll_environment();
            std::env::current_exe()
                .expect("current test executable")
                .parent()
                .expect("test executable directory")
                .to_path_buf()
        }
        "bundle" => {
            let dir = std::env::var("DX12_QA_BUNDLE_DIR")
                .map(PathBuf::from)
                .expect("DX12_QA_BUNDLE_DIR is required for DX12_QA_MODE=bundle");
            set_dll_environment(&dir);
            dir
        }
        other => panic!("unknown DX12_QA_MODE={other}; expected module or bundle"),
    };

    let found = probe_redstone_dlls();
    assert_eq!(
        found.len(),
        5,
        "the install must be probed for exactly five DLLs"
    );
    for (key, result) in &found {
        match result {
            Ok(path) => {
                let actual = assert_under(&expected, path);
                println!(
                    "[install-qa] {key}=ok path='{}' bytes={}",
                    actual.display(),
                    std::fs::metadata(&actual).map(|m| m.len()).unwrap_or(0)
                );
            }
            Err(error) => panic!("{key} did not load from {}: {error}", expected.display()),
        }
    }
}

/// A missing provider must produce the typed error with the searched candidates and an env hint;
/// it must not panic, abort, or silently fall back to a driver copy.
#[test]
#[ignore = "QA: run through scripts/qa-install.ps1 with an empty DX12_QA_MISSING_DIR"]
fn a_missing_provider_is_a_typed_dll_not_found() {
    if qa_mode().as_deref() != Some("missing") {
        println!("[install-qa] skipped: DX12_QA_MODE is not missing");
        return;
    }
    clear_dll_environment();
    let empty = std::env::var("DX12_QA_MISSING_DIR")
        .map(PathBuf::from)
        .expect("DX12_QA_MISSING_DIR is required for DX12_QA_MODE=missing");
    assert!(
        empty.is_dir(),
        "DX12_QA_MISSING_DIR must exist: {}",
        empty.display()
    );
    set_dll_environment(&empty);

    let error = Module::load(&UPSCALER_DLL)
        .map(|module| module.path.clone())
        .expect_err("an empty install directory must not satisfy the upscaler load");
    let text = error.to_string();
    match error {
        FfxError::DllNotFound {
            dll,
            searched,
            env_hint,
        } => {
            assert_eq!(dll, "amd_fidelityfx_upscaler_dx12.dll");
            assert!(
                searched.contains(&empty.to_string_lossy().into_owned()),
                "the error must name the candidate it searched; got: {text}"
            );
            assert!(
                env_hint.contains("DX12_FSR4_DLL_DIR"),
                "the error must name the override variable; got: {text}"
            );
            println!("[install-qa] typed DllNotFound: {text}");
        }
        other => panic!("expected FfxError::DllNotFound, got {other:?}: {text}"),
    }
}

/// Install QA finding F3 plus the hardened loader (P0.2): the loader must not resolve a
/// driver/System32 copy of
/// `amd_fidelityfx_dx12.dll` when the install layout is elsewhere. Before the fix, the second
/// loader file name was only ever tried on the system path *after* the first file name had been
/// tried everywhere, so `C:\Windows\System32\amd_fidelityfx_dx12.dll` won over
/// `$DX12_FSR4_DLL_DIR\amd_fidelityfx_loader_dx12.dll`; the loader then loaded a provider from
/// the driver instead of the pinned SDK 2.4.0 bundle. The bare-name step is gone entirely.
#[test]
#[ignore = "QA: run through scripts/qa-install.ps1 (needs an empty dir; no GPU, no client)"]
fn the_product_does_not_fall_back_to_a_system_copy() {
    if qa_mode().as_deref() != Some("strict") {
        println!("[install-qa] skipped: DX12_QA_MODE is not strict");
        return;
    }
    let empty = std::env::var("DX12_QA_EMPTY_DIR")
        .map(PathBuf::from)
        .expect("DX12_QA_EMPTY_DIR is required for DX12_QA_MODE=strict");
    assert!(
        empty.is_dir(),
        "DX12_QA_EMPTY_DIR must exist: {}",
        empty.display()
    );
    clear_dll_environment();
    set_dll_environment(&empty);
    set_legacy_system_fallback(false);

    let strict = Module::load(&LOADER_DLL).map(|module| module.path.clone());
    match strict {
        Ok(path) => panic!("the loader resolved '{path}' without DX12_ALLOW_SYSTEM_FFX"),
        Err(error) => {
            let text = error.to_string();
            assert!(
                matches!(error, FfxError::DllNotFound { .. }),
                "expected typed DllNotFound, got {error:?}: {text}"
            );
            assert!(
                !text.contains("C:\\Windows\\System32"),
                "the product must not name a System32 candidate: {text}"
            );
            println!("[install-qa] strict DllNotFound: {text}");
        }
    }

    // The retired opt-in must be inert: a bare name can never become a candidate again.
    set_legacy_system_fallback(true);
    let opted_in = Module::load(&LOADER_DLL).map(|module| module.path.clone());
    match opted_in {
        Ok(path) => panic!(
            "DX12_ALLOW_SYSTEM_FFX is retired, but a system copy loaded: '{path}' (no bare-name, \
             CWD, PATH or System32 candidate may exist)"
        ),
        Err(error) => {
            let text = error.to_string();
            assert!(
                matches!(error, FfxError::DllNotFound { .. }),
                "expected typed DllNotFound, got {error:?}: {text}"
            );
            assert!(
                text.contains("amd_fidelityfx_dx12.dll ["),
                "the error must still name the absolute candidates: {text}"
            );
            assert!(
                !text.contains("C:\\Windows\\System32"),
                "the retired opt-in must not name a System32 candidate: {text}"
            );
            println!(
                "[install-qa] no system-path fallback even with DX12_ALLOW_SYSTEM_FFX=1: {text}"
            );
        }
    }
    set_legacy_system_fallback(false);
}

/// Deterministic typed-error check with no dependency on the machine's driver or bundle. This is
/// the test that runs by default, so `cargo test -p redstone-ffx` covers the failure typing even on
/// a clean checkout.
#[test]
fn a_missing_dll_is_a_typed_error_not_a_panic() {
    static MISSING: DllSpec = DllSpec {
        key: "install-qa-missing",
        env_vars: &["DX12_FSR4_DLL_DIR"],
        file_names: &["redstone_install_qa_missing.dll"],
        required_exports: &[],
    };

    let empty = std::env::temp_dir().join(format!(
        "redstone-install-qa-missing-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&empty).expect("create empty DLL directory");
    clear_dll_environment();
    set_dll_environment(&empty);

    let error = Module::load(&MISSING)
        .map(|module| module.path.clone())
        .expect_err("a unique, absent DLL name must not load");
    let text = error.to_string();
    assert!(
        matches!(error, FfxError::DllNotFound { .. }),
        "expected typed DllNotFound, got {error:?}: {text}"
    );
    assert!(text.contains("redstone_install_qa_missing.dll"), "{text}");
    assert!(text.contains("DX12_FSR4_DLL_DIR"), "{text}");
    println!("[install-qa] typed DllNotFound (fixture): {text}");

    let _ = std::fs::remove_dir_all(&empty);
}
