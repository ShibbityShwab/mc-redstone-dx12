//! Diagnostics for the Rust renderer.
//!
//! Native diagnostics never reach Minecraft's `latest.log` when written to stderr; the file sink is
//! `<workspace>\dll-diag.log` (and `dll-diag-validation.log` for validation runs), matching the C++
//! renderer's contract. Keep the channel selection here so every crate logs the same way.

use std::path::PathBuf;

/// Resolve the diagnostic workspace directory.
///
/// Order: `DX12_WORKSPACE` -> directory containing `dx12_mc.dll` -> current working directory.
pub fn workspace_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DX12_WORKSPACE") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Path of the main diagnostic log.
pub fn log_path() -> PathBuf {
    workspace_dir().join("dll-diag.log")
}

