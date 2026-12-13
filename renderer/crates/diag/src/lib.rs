//! Diagnostics for the Rust renderer.
//!
//! Native diagnostics never reach Minecraft's `latest.log` when written to stderr; the file sink is
//! `<workspace>\dll-diag.log` (and `dll-diag-validation.log` for validation runs), matching the C++
//! renderer's contract. Keep the channel selection here so every crate logs the same way.

use std::path::PathBuf;

/// Resolve the diagnostic workspace directory.
///
/// Order: `DX12_WORKSPACE` (deploy/bench set it) -> current working directory.
///
/// TODO(W1): the C++ contract's second fallback is the directory containing `dx12_mc.dll`
/// (`GetModuleHandleExW` + `GetModuleFileNameW`). `current_exe()` is javaw's directory, not the
/// DLL's, so it is deliberately not used; add the module-path lookup with the diagnostics sink.
pub fn workspace_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DX12_WORKSPACE") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Path of the main diagnostic log.
pub fn log_path() -> PathBuf {
    workspace_dir().join("dll-diag.log")
}
