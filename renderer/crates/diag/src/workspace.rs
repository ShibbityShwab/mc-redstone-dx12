//! Workspace resolution and artifact paths.
//!
//! Contract (`native/src/dx12_diag_log.cpp:34-58`, restated in
//! `renderer/docs/PORTING-MANIFEST-support.md` §1):
//!
//! 1. `$DX12_WORKSPACE` when set and non-empty (deploy/bench scripts set it to the repo root);
//! 2. the directory containing `dx12_mc.dll`
//!    (`GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
//!    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT)` + `GetModuleFileNameW`);
//! 3. the process current working directory.
//!
//! `std::env::current_exe()` is deliberately **not** used: under Minecraft that is the `javaw`
//! directory, not the DLL's directory, and the C++ renderer never wrote there.
//!
//! # Why this file is the only non-test `unsafe`
//!
//! Resolving the DLL directory requires two `kernel32` calls. The workspace follows the repo
//! rule (`renderer/README.md`): `unsafe` is allowed only where a platform boundary makes it
//! unavoidable, and the exception is localized. `redstone-diag` is `#![deny(unsafe_code)]` at
//! the crate root; the `win` submodule below is the single production-code
//! `#[allow(unsafe_code)]`. Every other production module is safe Rust, including the file
//! sinks; the only other `unsafe` is `std::env::set_var` in the `#[cfg(test)]` helper that
//! serializes the environment tests.
//!
//! A foreign-function dependency (`windows-sys`) would be the alternative, but only two
//! functions are needed and the crate is otherwise dependency-free, so the narrow
//! `#[link(name = "kernel32")]` block is preferable.

use std::path::PathBuf;

/// Environment variable that overrides the diagnostic workspace.
pub const WORKSPACE_ENV: &str = "DX12_WORKSPACE";

/// Main diagnostic log file name (`dx12_diag_log.cpp:99`).
pub const MAIN_LOG_NAME: &str = "dll-diag.log";

/// Validation log file name (`dx12_device.cpp:406-408`).
pub const VALIDATION_LOG_NAME: &str = "dll-diag-validation.log";

/// Resolve the diagnostic workspace directory.
///
/// The environment variable is read on every call (cheap, and it is what makes the temp-dir
/// override testable); the module lookup only runs when the override is absent. The oracle
/// resolves the same ordering once and caches it, which is equivalent in practice because the
/// value does not change during a run.
pub fn workspace_dir() -> PathBuf {
    if let Some(dir) = env_workspace() {
        return dir;
    }
    if let Some(dir) = module_dir() {
        return dir;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn env_workspace() -> Option<PathBuf> {
    let value = std::env::var_os(WORKSPACE_ENV)?;
    if value.is_empty() {
        return None;
    }
    Some(PathBuf::from(value))
}

/// `<workspace>/<name>` — the Rust `diagArtifactPath` helper.
///
/// The C++ helper joins with `\`; `PathBuf::join` produces the platform separator and keeps a
/// workspace that already ends in a separator from doubling it.
pub fn artifact_path(name: &str) -> PathBuf {
    workspace_dir().join(name)
}

/// Path of the main diagnostic log.
pub fn log_path() -> PathBuf {
    artifact_path(MAIN_LOG_NAME)
}

/// Path of the validation diagnostic log.
pub fn validation_log_path() -> PathBuf {
    artifact_path(VALIDATION_LOG_NAME)
}

#[cfg(windows)]
fn module_dir() -> Option<PathBuf> {
    win::module_dir()
}

#[cfg(not(windows))]
fn module_dir() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    //! The crate's only foreign-function boundary.
    //!
    //! Two `kernel32` imports are enough to answer "which file is this code in?", which is the
    //! only way to find `dx12_mc.dll` from inside `javaw.exe`. The declarations mirror
    //! `dx12_diag_log.cpp:40-55` exactly, including the `MAX_PATH` truncation check: a path that
    //! does not fit falls through to the CWD rather than returning a truncated directory.

    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
    const MAX_PATH: usize = 260;

    /// The address handed to `GetModuleHandleExW` is this static, not `&workspace_dir`: casting a
    /// generic function item to a raw pointer is awkward, and any address inside the module is
    /// equivalent for `GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS`.
    static MODULE_ADDRESS_MARKER: u8 = 0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, module_name: *const u16, module: *mut *mut c_void)
        -> i32;
        fn GetModuleFileNameW(module: *mut c_void, filename: *mut u16, size: u32) -> u32;
    }

    pub(super) fn module_dir() -> Option<PathBuf> {
        let mut module: *mut c_void = std::ptr::null_mut();
        let address = &MODULE_ADDRESS_MARKER as *const u8 as *const u16;
        // SAFETY: `address` points at a static in this module and is only used by the kernel to
        // look the module up; the flags request no reference-count change and no name lookup.
        // `module` is a valid out-pointer. This is the same call the oracle makes at
        // `dx12_diag_log.cpp:42-44`.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                address,
                &mut module,
            )
        };
        if ok == 0 || module.is_null() {
            return None;
        }

        let mut buffer = [0_u16; MAX_PATH];
        // SAFETY: `module` came from the successful `GetModuleHandleExW` above; `buffer` is a
        // writable array of `MAX_PATH` UTF-16 code units and the size argument matches it.
        let len =
            unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), MAX_PATH as u32) } as usize;
        // `GetModuleFileNameW` returns the buffer size (and may split a surrogate pair) when the
        // path does not fit. The oracle treats that as "unknown" and falls through to the CWD
        // (`dx12_diag_log.cpp:45-54`); do the same instead of returning a truncated directory.
        if len == 0 || len >= MAX_PATH {
            return None;
        }

        let path = String::from_utf16_lossy(&buffer[..len]);
        Path::new(&path).parent().map(Path::to_path_buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{EnvGuard, TempDir, env_lock};

    #[test]
    fn dx12_workspace_override_wins_and_artifacts_resolve_beside_it() {
        let _lock = env_lock();
        let temp = TempDir::new("workspace");
        let _guard = EnvGuard::set(WORKSPACE_ENV, temp.path());

        assert_eq!(workspace_dir(), temp.path());
        assert_eq!(artifact_path("dump.pgm"), temp.path().join("dump.pgm"));
        assert_eq!(log_path(), temp.path().join(MAIN_LOG_NAME));
        assert_eq!(validation_log_path(), temp.path().join(VALIDATION_LOG_NAME));
    }

    #[test]
    fn empty_workspace_value_is_ignored_like_the_oracle() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(WORKSPACE_ENV, "");

        // An empty override must fall through, not resolve to `""` (which would make every
        // artifact path relative to the CWD unexpectedly).
        assert!(!workspace_dir().as_os_str().is_empty());
    }

    #[test]
    fn module_directory_fallback_resolves_a_real_directory() {
        let _lock = env_lock();
        let _guard = EnvGuard::remove(WORKSPACE_ENV);

        // This builds the DLL/test binary's directory through the two kernel32 calls (the test
        // binary itself when not linked into dx12_mc.dll). It proves the FFI block runs and
        // returns a usable directory; the real DLL path is a W2 client-run check.
        let dir = workspace_dir();
        assert!(dir.is_absolute(), "workspace should be absolute: {dir:?}");
        assert!(dir.is_dir(), "workspace should exist: {dir:?}");
    }
}
