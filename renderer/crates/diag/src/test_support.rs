//! Test-only helpers: unique temp directories and serialized environment mutation.
//!
//! The crate has no dev-dependencies, so this module only uses `std`. Environment mutation is
//! serialized by [`env_lock`]: `std::env::set_var` is `unsafe` in edition 2024 precisely
//! because concurrent reads are unsound, and several tests need `DX12_WORKSPACE` /
//! `DX12_DEBUG_LAYER` / `DX12_LOG_VERBOSE` set to a temporary value. Every test that touches
//! the process environment takes the lock; tests that only use an explicit sink path do not
//! touch it at all.
#![allow(unsafe_code)]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// Serializes tests that read or mutate the process environment.
pub(crate) fn env_lock() -> MutexGuard<'static, ()> {
    let mutex = ENV_LOCK.get_or_init(|| Mutex::new(()));
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A uniquely named directory under the build target directory, removed on drop.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let path = temp_root().join(format!(
            "redstone-diag-{label}-{}-{id}-{nonce}",
            std::process::id()
        ));
        if let Err(error) = fs::create_dir_all(&path) {
            panic!("create temp dir {}: {error}", path.display());
        }
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

/// Directory under the crate's `target/` used for test artifacts.
///
/// The OS temp directory is the conventional choice, but the DSH Windows file sandbox denies
/// writes there for spawned test binaries while `target/` is writable (and gitignored). Keeping
/// the test root under `target/` also means a failed test leaves its evidence beside the build
/// it belongs to instead of in a machine-wide directory.
fn temp_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    match manifest.parent().and_then(Path::parent) {
        Some(renderer) => renderer.join("target").join("diag-tests"),
        None => env::temp_dir().join("redstone-diag-tests"),
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Sets an environment variable and restores the previous value on drop.
pub(crate) struct EnvGuard {
    name: &'static str,
    previous: Option<OsString>,
}

impl EnvGuard {
    pub(crate) fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = env::var_os(name);
        // SAFETY: tests that mutate the process environment hold `env_lock`, and no test spawns
        // a thread that reads it concurrently.
        unsafe { env::set_var(name, value.as_ref()) };
        Self { name, previous }
    }

    pub(crate) fn remove(name: &'static str) -> Self {
        let previous = env::var_os(name);
        // SAFETY: see `set`.
        unsafe { env::remove_var(name) };
        Self { name, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: see `EnvGuard::set`; the guard is dropped while the test still holds the lock
        // because the guard is declared after it.
        unsafe {
            match self.previous.take() {
                Some(value) => env::set_var(self.name, value),
                None => env::remove_var(self.name),
            }
        }
    }
}
