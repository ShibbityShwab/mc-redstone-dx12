//! Persistent PSO cache: a versioned wrapper around `ID3D12PipelineLibrary`.
//!
//! Adapted from Microsoft's `D3D12PipelineStateCache` sample (`PSOLibrary.cpp` /
//! `MemoryMappedPipelineLibrary.cpp`, DirectX-Graphics-Samples pin
//! `f07dd946f12850a735847a3eff51e1245a2327aa`, MIT). The sample's two mechanisms are a
//! serialized `ID3D12PipelineLibrary` and per-PSO cached blobs; this module implements the
//! library mechanism, with the in-memory [`PipelineCache`](crate::pipeline::PipelineCache) as
//! the fallback.
//!
//! The identity is **our** [`PipelineKey`], not the sample's effect name. Each PSO is stored
//! under `rr-g<key><variant>` (the 128-bit `CreateInfo` digest plus `d`/`n` for the depth
//! variant). The library itself still compares the full `D3D12_GRAPHICS_PIPELINE_STATE_DESC`
//! on load, so a stale entry is a miss (and is recreated), never a wrong PSO.
//!
//! # Versioning and invalidation
//!
//! A small text header wraps the binary library blob:
//!
//! ```text
//! RRPSO1
//! format=1
//! renderer=redstone-gpu-0.1.0+dev
//! adapter_luid=0000000000000000
//! driver=31.0.24031.1005
//! runtime=10.0.26100.1
//! feature_level=12_2
//! shader_model=6.8
//! compiler=10.0.26100.1
//! blob_len=123456
//! blob_fnv=0123456789abcdef
//! header_fnv=...
//!
//! <ID3D12PipelineLibrary serialized blob>
//! ```
//!
//! The header is checked before the blob reaches `CreatePipelineLibrary`. A mismatch deletes
//! the file and opens an empty library; a corrupt header/checksum does the same. That is the
//! same policy as the sample's `E_INVALIDARG` / `D3D12_ERROR_ADAPTER_NOT_FOUND` /
//! `D3D12_ERROR_DRIVER_VERSION_MISMATCH` handling, with the adapter/driver check made explicit
//! and human-readable.
//!
//! # Capability gate and Agility
//!
//! `ID3D12PipelineLibrary` is an OS-runtime interface (`ID3D12Device1`, Windows 10 1607+,
//! WDDM 2.1+). The support gate is `D3D12_FEATURE_SHADER_CACHE` /
//! `D3D12_SHADER_CACHE_SUPPORT_LIBRARY`; **no Agility SDK is required or used**. Without the
//! bit the cache is an in-memory no-op (the identity cache still works), and the reason is
//! logged once.
//!
//! # Lifetime rules (the sample's hard-won details)
//!
//! * `CreatePipelineLibrary` does **not** copy the blob; [`PsoLibrary::backing`] owns it and is
//!   never mutated while the library is alive. Serialization writes to a separate `Vec`, so the
//!   library stays valid after a flush (the sample had to stop using its library after writing
//!   into the memory-mapped file).
//! * Writes are temp-file + `rename` (atomic on one volume); a partial file can never be read
//!   as a valid library.
//! * `LoadGraphicsPipeline` returning `E_INVALIDARG` is the documented "not stored / desc
//!   differs" miss; every other failure is logged and treated as a miss. PSO creation never
//!   fails because the cache failed.
//! * `StorePipeline` returning `E_INVALIDARG` means the name is already stored (a digest
//!   collision); it is counted, not fatal.
//!
//! # Threading
//!
//! The library is owned by the session's `PipelineCache` and is not `Sync`; the sample's
//! caveat applies (a library used from multiple threads must serialize its own access). This
//! crate's single render-thread pipeline creation path is the only caller.
//!
//! # Counter contract
//!
//! Every open, load, store and flush updates both [`PsoCacheStats`] and a
//! `gpu.pso_cache.*` [`redstone_diag`] counter. The open line also carries the startup cost:
//!
//! ```text
//! [dx12-pso] library open path=... state=loaded blob=1234B startup_us=812 library=yes ...
//! ```
//!
//! The first-use hit/miss totals are logged again at every flush, so a harness can read them
//! from `dll-diag.log` without a counter snapshot.

#![allow(unsafe_code)] // D3D12 pipeline-library, version-resource and module-path calls.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use thiserror::Error;
use windows::Win32::Foundation::{
    D3D12_ERROR_ADAPTER_NOT_FOUND, D3D12_ERROR_DRIVER_VERSION_MISMATCH, E_INVALIDARG,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_GRAPHICS_PIPELINE_STATE_DESC, ID3D12Device1, ID3D12PipelineLibrary, ID3D12PipelineState,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_UNSUPPORTED, IDXGIDevice};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::{Interface, PCWSTR};

use redstone_diag::{Level, counter, diag, evidence};

use crate::device::{Device, feature_level_text};
use crate::error::{Hr, hr_code};
use crate::pipeline::PipelineKey;

/// Enable the persistent cache with `DX12_PSO_CACHE=1` (also accepts `true`/`on`/`yes`).
///
/// The shipped default is [`DEFAULT_ENABLED`] (`false`) until the GPU probe and one client run
/// provide evidence; the switch is kept as an explicit enable/disable so flipping the default
/// is one constant.
pub const ENABLE_ENV: &str = "DX12_PSO_CACHE";

/// Override the cache directory (`%LOCALAPPDATA%\RedstoneRender\pso-cache` by default).
pub const DIRECTORY_ENV: &str = "DX12_PSO_CACHE_DIR";

/// File name inside the cache directory.
pub const CACHE_FILE_NAME: &str = "pipeline-library.bin";

/// Header format version. Bump for any incompatible header/blob layout change.
pub const CACHE_FORMAT_VERSION: u32 = 1;

/// Hard cap on the persisted library. Larger libraries are kept in memory only.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Number of first-use stores that are flushed eagerly (so a cold launch persists its warm-up
/// PSOs before the player can close the process).
pub const DEFAULT_EAGER_FLUSHES: u32 = 8;

/// After the eager window, flush after this many additional stores.
pub const DEFAULT_FLUSH_INTERVAL: u32 = 24;

/// Shipped default for the persistent cache.
///
/// `false` is deliberate: this task had no GPU/client evidence (`PSO-CACHE.md` §9). The owner
/// gate flips this to `true` (or a run sets `DX12_PSO_CACHE=1`) once the probe and a client
/// session have passed.
pub const DEFAULT_ENABLED: bool = false;

const MAGIC: &[u8] = b"RRPSO1";
const HEADER_TERMINATOR: &[u8] = b"\n\n";
const HEADER_CHECKSUM_PREFIX: &[u8] = b"\nheader_fnv=";
const MAX_HEADER_BYTES: usize = 16 * 1024;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x1000_0000_01b3;
const FILE_VERSION_SIGNATURE: u32 = 0xFEEF_04BD;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The version tuple that decides whether a cache file belongs to this renderer/host.
///
/// Every field except [`Self::format`] is a string so the header is self-describing in a log
/// or a hex dump. `renderer` also carries an optional compile-time `REDSTONE_BUILD_ID`; the
/// descriptor comparison inside `ID3D12PipelineLibrary` remains the final correctness gate, so
/// an unset build id cannot return a wrong PSO (it only weakens whole-file invalidation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsoCacheVersion {
    /// Header/layout version ([`CACHE_FORMAT_VERSION`]).
    pub format: u32,
    /// Renderer crate name/version plus an optional build id.
    pub renderer: String,
    /// `DXGI_ADAPTER_DESC1::AdapterLuid` in the oracle's `%08X%08X` form.
    pub adapter_luid: String,
    /// UMD driver version from `IDXGIAdapter::CheckInterfaceSupport(IDXGIDevice)`.
    pub driver: String,
    /// OS D3D12 runtime file version (`d3d12core.dll` when present, else `d3d12.dll`).
    pub runtime: String,
    /// `D3D_FEATURE_LEVEL` as `12_2`/`12_1`.
    pub feature_level: String,
    /// `DeviceCaps::shader_model` as `6.8` (the P0.1 caps probe owns the query).
    pub shader_model: String,
    /// `d3dcompiler_47.dll` file version (the DXBC compiler that produced our bytecode).
    pub compiler: String,
}

impl PsoCacheVersion {
    /// Probe the live device for the version tuple.
    pub fn current(device: &Device) -> Self {
        Self {
            format: CACHE_FORMAT_VERSION,
            renderer: renderer_build_id(),
            adapter_luid: device.adapter_info().luid.text(),
            driver: driver_version(device.raw_adapter()),
            runtime: system_file_version(&["d3d12core.dll", "d3d12.dll"]),
            feature_level: feature_level_text(device.caps().feature_level),
            shader_model: device.caps().shader_model.text(),
            compiler: system_file_version(&["d3dcompiler_47.dll"]),
        }
    }
}

/// A typed header/version mismatch, naming the first field that differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheVersionMismatch {
    /// Cached header field.
    pub field: &'static str,
    /// Value in the file.
    pub cached: String,
    /// Value probed now.
    pub current: String,
}

impl fmt::Display for CacheVersionMismatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} mismatch (cached '{}', current '{}')",
            self.field, self.cached, self.current
        )
    }
}

/// Why [`read_cache_file`] refused a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncompatibleKind {
    /// The header's version tuple does not match this host.
    VersionMismatch,
    /// The header, length or checksum is invalid.
    Corrupt,
    /// The file could not be read (permissions, a directory, ...).
    Io,
}

/// The result of reading a cache file without touching the device.
#[derive(Debug)]
pub enum CacheFileLoad {
    /// The file does not exist: start with an empty library.
    Missing,
    /// A valid file whose version matches the current host.
    Loaded {
        /// The decoded header.
        version: PsoCacheVersion,
        /// The raw `ID3D12PipelineLibrary` blob.
        blob: Vec<u8>,
    },
    /// The file exists but must be deleted and replaced by an empty library.
    Incompatible {
        /// Human-readable reason for the evidence line.
        reason: String,
        /// Classification for counters.
        kind: IncompatibleKind,
    },
}

/// A malformed or unsupported cache file.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PsoCacheFileError {
    /// The file does not start with [`MAGIC`].
    #[error("bad magic (not an RRPSO1 cache file)")]
    BadMagic,
    /// The header is too large to be one of ours.
    #[error("header is too large ({bytes} bytes)")]
    HeaderTooLarge {
        /// Observed header length.
        bytes: usize,
    },
    /// A required header field is missing.
    #[error("missing header field '{0}'")]
    MissingField(&'static str),
    /// The header contains a field twice.
    #[error("duplicate header field '{0}'")]
    DuplicateField(String),
    /// A header line is not `key=value`.
    #[error("malformed header line")]
    MalformedLine,
    /// A numeric field does not parse.
    #[error("invalid header value for '{0}'")]
    InvalidValue(&'static str),
    /// The header checksum does not match.
    #[error("header checksum mismatch")]
    HeaderChecksum,
    /// The blob length does not match the header.
    #[error("blob length mismatch (header {expected}, file {actual})")]
    BlobLength {
        /// Length recorded in the header.
        expected: u64,
        /// Length actually present.
        actual: u64,
    },
    /// The blob checksum does not match.
    #[error("blob checksum mismatch")]
    BlobChecksum,
}

/// The decoded header and blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedCacheFile {
    /// The version tuple stored in the header.
    pub version: PsoCacheVersion,
    /// The raw library blob.
    pub blob: Vec<u8>,
}

/// Cache tuning. The defaults are the shipped policy; tests pass explicit values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsoCacheConfig {
    /// `false` turns the persistent cache into a no-op (in-memory identity cache only).
    pub enabled: bool,
    /// Explicit directory; `None` means `%LOCALAPPDATA%\RedstoneRender\pso-cache`.
    pub directory: Option<PathBuf>,
    /// Hard cap on the serialized library.
    pub max_file_bytes: u64,
    /// Number of first-use stores flushed eagerly.
    pub eager_flushes: u32,
    /// Flush interval after the eager window.
    pub flush_interval: u32,
}

impl Default for PsoCacheConfig {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_ENABLED,
            directory: None,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            eager_flushes: DEFAULT_EAGER_FLUSHES,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
        }
    }
}

impl PsoCacheConfig {
    /// Read `DX12_PSO_CACHE` / `DX12_PSO_CACHE_DIR`.
    pub fn from_env() -> Self {
        let enabled = enabled_from_env_value(std::env::var(ENABLE_ENV).ok().as_deref());
        let directory = std::env::var_os(DIRECTORY_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Self {
            enabled,
            directory,
            ..Self::default()
        }
    }

    /// A config rooted at `directory` (used by tests and the GPU probe).
    pub fn for_directory(directory: impl Into<PathBuf>) -> Self {
        Self {
            enabled: true,
            directory: Some(directory.into()),
            ..Self::default()
        }
    }

    /// The cache file path, or `None` when no per-user directory can be resolved.
    pub fn path(&self) -> Option<PathBuf> {
        let root = self
            .directory
            .clone()
            .or_else(|| default_cache_root(std::env::var_os("LOCALAPPDATA")));
        root.map(|root| root.join(CACHE_FILE_NAME))
    }
}

/// Counters exposed by [`PsoLibrary`].
///
/// The `redstone_diag` counter names are the process-wide form; this struct is the handle a
/// caller or a GPU probe can read without a global snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PsoCacheStats {
    /// Libraries opened from a valid file.
    pub opened: u64,
    /// Files deleted because the version or checksum did not match.
    pub invalidated: u64,
    /// Incompatibilities caused by a version field.
    pub version_mismatches: u64,
    /// Incompatibilities caused by a corrupt file.
    pub corrupt_files: u64,
    /// Graphics PSOs served by the library.
    pub load_hits: u64,
    /// Graphics PSO loads that returned `E_INVALIDARG` (created and stored).
    pub load_misses: u64,
    /// Loads that failed for a reason other than "not stored".
    pub load_failures: u64,
    /// PSOs stored successfully.
    pub stores: u64,
    /// Stores rejected by the library (duplicate name or driver error).
    pub store_failures: u64,
    /// Successful atomic serializations.
    pub flush_ok: u64,
    /// Failed serializations/writes.
    pub flush_failed: u64,
    /// Startup blob size (0 for an empty/new cache).
    pub startup_blob_bytes: u64,
    /// Time spent reading + `CreatePipelineLibrary` during open.
    pub startup_micros: u64,
}

/// A live `ID3D12PipelineLibrary` plus its versioned backing file.
pub struct PsoLibrary {
    library: ID3D12PipelineLibrary,
    /// The blob passed to `CreatePipelineLibrary`. **Never mutate**: the API does not copy it.
    backing: Vec<u8>,
    path: PathBuf,
    version: PsoCacheVersion,
    config: PsoCacheConfig,
    stats: PsoCacheStats,
    stores_since_flush: u32,
    total_stores: u64,
    write_disabled: bool,
}

impl fmt::Debug for PsoLibrary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PsoLibrary")
            .field("path", &self.path)
            .field("backing_bytes", &self.backing.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl PsoLibrary {
    /// Open the persistent library for `device`.
    ///
    /// Returns `None` (with one evidence line) when the feature is disabled, unsupported, or
    /// unusable. In every one of those cases pipeline creation falls back to the in-memory
    /// identity cache; this function never fails device creation.
    pub fn open(device: &Device, config: PsoCacheConfig) -> Option<Self> {
        let start = Instant::now();
        if !config.enabled {
            counter!("gpu.pso_cache.disabled").inc();
            diag!(
                Level::Debug,
                "[dx12-pso] persistent cache not enabled (set {ENABLE_ENV}=1); in-memory only"
            );
            return None;
        }
        let Some(shader_cache) = device.caps().shader_cache else {
            counter!("gpu.pso_cache.unsupported").inc();
            evidence(
                "[dx12-pso] in-memory only: D3D12_FEATURE_SHADER_CACHE is unsupported on this \
                 runtime",
            );
            return None;
        };
        if !shader_cache.library() {
            counter!("gpu.pso_cache.unsupported").inc();
            evidence(format!(
                "[dx12-pso] in-memory only: shader cache plan={} flags={} (LIBRARY bit absent)",
                shader_cache.plan().label(),
                shader_cache.flags_text()
            ));
            return None;
        }
        let Some(device1) = device.device1() else {
            counter!("gpu.pso_cache.unsupported").inc();
            evidence(
                "[dx12-pso] in-memory only: ID3D12Device1 is unavailable (no pipeline library)",
            );
            return None;
        };
        let Some(path) = config.path() else {
            counter!("gpu.pso_cache.unsupported").inc();
            evidence(format!(
                "[dx12-pso] in-memory only: no cache directory (set {DIRECTORY_ENV})"
            ));
            return None;
        };

        let version = PsoCacheVersion::current(device);
        let mut stats = PsoCacheStats::default();
        let (blob, mut state) = match read_cache_file(&path, &version, config.max_file_bytes) {
            CacheFileLoad::Missing => (Vec::new(), "empty"),
            CacheFileLoad::Loaded {
                version: cached,
                blob,
            } => {
                stats.startup_blob_bytes = blob.len() as u64;
                counter!("gpu.pso_cache.blob.bytes").add(blob.len() as u64);
                let _ = cached;
                (blob, "loaded")
            }
            CacheFileLoad::Incompatible { reason, kind } => {
                stats.invalidated += 1;
                counter!("gpu.pso_cache.invalidated").inc();
                match kind {
                    IncompatibleKind::VersionMismatch => {
                        stats.version_mismatches += 1;
                        counter!("gpu.pso_cache.version_mismatch").inc();
                    }
                    IncompatibleKind::Corrupt => {
                        stats.corrupt_files += 1;
                        counter!("gpu.pso_cache.corrupt").inc();
                    }
                    IncompatibleKind::Io => {}
                }
                evidence(format!(
                    "[dx12-pso] invalidating {}: {reason}",
                    path.display()
                ));
                // An I/O failure (permission denied, a directory in the way) is not evidence
                // that the file is bad; do not delete it. Version/checksum failures do.
                if kind != IncompatibleKind::Io {
                    invalidate_file(&path);
                }
                (Vec::new(), "invalidated")
            }
        };

        let mut backing = blob;
        let mut created = create_library(&device1, &backing);
        let first_failure = match &created {
            Ok(_) => None,
            Err(error) => Some(hr_code(error)),
        };
        if let Some(hr) = first_failure {
            if !backing.is_empty() && is_stale_library(hr) {
                // The runtime rejected a header-compatible blob (a driver/runtime change that
                // our probe could not see, or a file written by another runtime). Delete and
                // retry with an empty library, exactly like the sample.
                stats.invalidated += 1;
                counter!("gpu.pso_cache.invalidated").inc();
                evidence(format!(
                    "[dx12-pso] CreatePipelineLibrary rejected the stored blob (HRESULT \
                     0x{hr:08X}); deleting and starting empty"
                ));
                invalidate_file(&path);
                backing = Vec::new();
                stats.startup_blob_bytes = 0;
                state = "invalidated";
                created = create_library(&device1, &backing);
            }
        }
        let library = match created {
            Ok(library) => library,
            Err(error) => {
                let hr = hr_code(&error);
                if hr == DXGI_ERROR_UNSUPPORTED.0 as u32 {
                    counter!("gpu.pso_cache.unsupported").inc();
                    evidence(format!(
                        "[dx12-pso] in-memory only: CreatePipelineLibrary returned \
                         DXGI_ERROR_UNSUPPORTED (HRESULT 0x{hr:08X})"
                    ));
                } else {
                    counter!("gpu.pso_cache.fallback").inc();
                    diag!(
                        Level::Warn,
                        "[dx12-pso] CreatePipelineLibrary failed: HRESULT 0x{hr:08X}; \
                         in-memory only for this session"
                    );
                }
                return None;
            }
        };

        stats.opened = 1;
        stats.startup_micros = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        counter!("gpu.pso_cache.open").inc();
        counter!("gpu.pso_cache.startup.micros").add(stats.startup_micros);
        evidence(format!(
            "[dx12-pso] library open path={} state={state} blob={}B startup_us={} \
             luid={} driver={} runtime={} fl={} sm={} compiler={} renderer={}",
            path.display(),
            stats.startup_blob_bytes,
            stats.startup_micros,
            version.adapter_luid,
            version.driver,
            version.runtime,
            version.feature_level,
            version.shader_model,
            version.compiler,
            version.renderer
        ));
        Some(Self {
            library,
            backing,
            path,
            version,
            config,
            stats,
            stores_since_flush: 0,
            total_stores: 0,
            write_disabled: false,
        })
    }

    /// The cache file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The version tuple probed at open.
    pub const fn version(&self) -> &PsoCacheVersion {
        &self.version
    }

    /// Counters.
    pub const fn stats(&self) -> PsoCacheStats {
        self.stats
    }

    /// Bytes in the blob currently backing the library.
    pub fn backing_bytes(&self) -> usize {
        self.backing.len()
    }

    /// Try to load one graphics PSO.
    ///
    /// `E_INVALIDARG` is the documented miss and is counted as such. A hit returns the PSO
    /// without calling `CreateGraphicsPipelineState`; the caller keeps its own root signature.
    pub fn load_graphics(
        &mut self,
        name: &str,
        desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    ) -> Option<ID3D12PipelineState> {
        let wide = wide_str(name);
        // SAFETY: `wide` is NUL-terminated and outlives the call; `desc` and every pointer it
        // contains are valid for the duration of the call (the caller holds the bytecode/root
        // signature). `LoadGraphicsPipeline` does not retain `desc`.
        match unsafe {
            self.library
                .LoadGraphicsPipeline::<_, ID3D12PipelineState>(PCWSTR(wide.as_ptr()), desc)
        } {
            Ok(pso) => {
                self.stats.load_hits += 1;
                counter!("gpu.pso_cache.load.hit").inc();
                diag!(
                    Level::Debug,
                    "[dx12-pso] hit key={name} (LoadGraphicsPipeline)"
                );
                Some(pso)
            }
            Err(error) => {
                let hr = hr_code(&error);
                if hr == E_INVALIDARG.0 as u32 {
                    self.stats.load_misses += 1;
                    counter!("gpu.pso_cache.load.miss").inc();
                } else {
                    self.stats.load_failures += 1;
                    counter!("gpu.pso_cache.load.failed").inc();
                    diag!(
                        Level::Warn,
                        "[dx12-pso] LoadGraphicsPipeline({name}) failed: HRESULT 0x{hr:08X}; \
                         creating the PSO instead"
                    );
                }
                None
            }
        }
    }

    /// Store one graphics PSO, flushing according to [`PsoCacheConfig`].
    ///
    /// Returns `true` when the PSO was stored. A duplicate name (`E_INVALIDARG`, possible only
    /// on a digest collision) is counted and reported as `false`; the created PSO is still the
    /// one the caller uses.
    pub fn store_graphics(&mut self, name: &str, pso: &ID3D12PipelineState) -> bool {
        let wide = wide_str(name);
        // SAFETY: `wide` is NUL-terminated; the library adds its own reference to `pso`, which
        // the caller keeps alive in its GraphicsPipeline.
        let stored = unsafe { self.library.StorePipeline(PCWSTR(wide.as_ptr()), pso) };
        match stored {
            Ok(()) => {
                self.stats.stores += 1;
                self.total_stores += 1;
                self.stores_since_flush += 1;
                counter!("gpu.pso_cache.store.ok").inc();
                diag!(Level::Debug, "[dx12-pso] stored {name}");
                if should_flush(self.total_stores, self.stores_since_flush, &self.config) {
                    let _ = self.flush();
                }
                true
            }
            Err(error) => {
                self.stats.store_failures += 1;
                counter!("gpu.pso_cache.store.failed").inc();
                let hr = hr_code(&error);
                if hr == E_INVALIDARG.0 as u32 {
                    // Documented duplicate-name result: the entry already exists (our digest
                    // collided). Not a reason to fail the pipeline.
                    diag!(
                        Level::Info,
                        "[dx12-pso] StorePipeline({name}) says the name is already stored \
                         (HRESULT 0x{hr:08X}); keeping the existing entry"
                    );
                } else {
                    diag!(
                        Level::Warn,
                        "[dx12-pso] StorePipeline({name}) failed: HRESULT 0x{hr:08X}"
                    );
                }
                false
            }
        }
    }

    /// Serialize the library and atomically replace the cache file.
    ///
    /// Returns `true` when the file is current (including the no-op case where there is
    /// nothing to flush). After the first write failure the rest of the session keeps the
    /// library in memory and stops retrying, so a full/read-only disk cannot spam the log or
    /// stall rendering.
    pub fn flush(&mut self) -> bool {
        if self.write_disabled {
            return false;
        }
        if self.stores_since_flush == 0 {
            return true;
        }
        // SAFETY: the library is live; GetSerializedSize takes no pointer and is a query.
        let size = unsafe { self.library.GetSerializedSize() };
        if size == 0 {
            self.stores_since_flush = 0;
            return true;
        }
        if size as u64 > self.config.max_file_bytes {
            counter!("gpu.pso_cache.flush.too_large").inc();
            diag!(
                Level::Warn,
                "[dx12-pso] serialized library is {}B (cap {}B); keeping it in memory only",
                size,
                self.config.max_file_bytes
            );
            self.write_disabled = true;
            return false;
        }
        let mut blob = vec![0u8; size];
        // SAFETY: `blob` is exactly `GetSerializedSize()` bytes and the write is bounded by it.
        if let Err(error) = unsafe { self.library.Serialize(&mut blob) } {
            self.stats.flush_failed += 1;
            counter!("gpu.pso_cache.flush.failed").inc();
            diag!(
                Level::Warn,
                "[dx12-pso] ID3D12PipelineLibrary::Serialize failed: HRESULT 0x{:08X}; \
                 keeping the library in memory",
                hr_code(&error)
            );
            self.write_disabled = true;
            return false;
        }
        let bytes = encode_cache_file(&self.version, &blob);
        match atomic_write(&self.path, &bytes) {
            Ok(()) => {
                self.stats.flush_ok += 1;
                self.stores_since_flush = 0;
                counter!("gpu.pso_cache.flush.ok").inc();
                evidence(format!(
                    "[dx12-pso] flush path={} bytes={} stores={} hits={} misses={}",
                    self.path.display(),
                    bytes.len(),
                    self.stats.stores,
                    self.stats.load_hits,
                    self.stats.load_misses
                ));
                true
            }
            Err(error) => {
                self.stats.flush_failed += 1;
                counter!("gpu.pso_cache.flush.failed").inc();
                diag!(
                    Level::Warn,
                    "[dx12-pso] atomic cache write {} failed: {error}; keeping the library in \
                     memory",
                    self.path.display()
                );
                self.write_disabled = true;
                false
            }
        }
    }
}

impl Drop for PsoLibrary {
    fn drop(&mut self) {
        if self.stores_since_flush > 0 && !self.write_disabled {
            let _ = self.flush();
        }
    }
}

/// The library name for one graphics PSO variant.
///
/// The digest is [`PipelineKey::compact_hex`], so a rename never changes the cache entry and
/// the two depth variants of one `CreateInfo` get distinct names.
pub fn graphics_library_name(key: PipelineKey, with_depth: bool) -> String {
    format!(
        "rr-g{}-{}",
        key.compact_hex(),
        if with_depth { "d" } else { "n" }
    )
}

/// Encode a version header followed by a library blob.
pub fn encode_cache_file(version: &PsoCacheVersion, blob: &[u8]) -> Vec<u8> {
    let fields = [
        ("format", version.format.to_string()),
        ("renderer", header_safe(&version.renderer)),
        ("adapter_luid", header_safe(&version.adapter_luid)),
        ("driver", header_safe(&version.driver)),
        ("runtime", header_safe(&version.runtime)),
        ("feature_level", header_safe(&version.feature_level)),
        ("shader_model", header_safe(&version.shader_model)),
        ("compiler", header_safe(&version.compiler)),
        ("blob_len", blob.len().to_string()),
        ("blob_fnv", format!("{:016x}", fnv1a64(blob))),
    ];
    let body = fields
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("\n");
    let checksum = fnv1a64(body.as_bytes());
    let mut bytes = Vec::with_capacity(MAGIC.len() + body.len() + 64 + blob.len());
    bytes.extend_from_slice(MAGIC);
    bytes.push(b'\n');
    bytes.extend_from_slice(body.as_bytes());
    bytes.extend_from_slice(format!("\nheader_fnv={checksum:016x}\n\n").as_bytes());
    bytes.extend_from_slice(blob);
    bytes
}

/// Decode and checksum-validate a cache file.
pub fn decode_cache_file(bytes: &[u8]) -> Result<DecodedCacheFile, PsoCacheFileError> {
    let separator = find_subslice(bytes, HEADER_TERMINATOR)
        .ok_or(PsoCacheFileError::MissingField("header terminator"))?;
    if separator > MAX_HEADER_BYTES {
        return Err(PsoCacheFileError::HeaderTooLarge { bytes: separator });
    }
    let header = &bytes[..separator];
    let blob = &bytes[separator + HEADER_TERMINATOR.len()..];

    let rest = header
        .strip_prefix(MAGIC)
        .and_then(|header| header.strip_prefix(b"\n"))
        .ok_or(PsoCacheFileError::BadMagic)?;
    let checksum_at = find_subslice(rest, HEADER_CHECKSUM_PREFIX)
        .ok_or(PsoCacheFileError::MissingField("header_fnv"))?;
    let body = &rest[..checksum_at];
    let checksum_text = std::str::from_utf8(&rest[checksum_at + HEADER_CHECKSUM_PREFIX.len()..])
        .map_err(|_| PsoCacheFileError::InvalidValue("header_fnv"))?;
    let checksum = u64::from_str_radix(checksum_text.trim(), 16)
        .map_err(|_| PsoCacheFileError::InvalidValue("header_fnv"))?;
    if fnv1a64(body) != checksum {
        return Err(PsoCacheFileError::HeaderChecksum);
    }

    let mut fields: HashMap<&str, &str> = HashMap::new();
    for line in body.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(line).map_err(|_| PsoCacheFileError::MalformedLine)?;
        let (name, value) = line
            .split_once('=')
            .ok_or(PsoCacheFileError::MalformedLine)?;
        if fields.insert(name, value).is_some() {
            return Err(PsoCacheFileError::DuplicateField(name.to_owned()));
        }
    }
    let required = |name: &'static str| {
        fields
            .get(name)
            .copied()
            .ok_or(PsoCacheFileError::MissingField(name))
    };
    let parse_u32 = |name: &'static str| {
        required(name)?
            .parse::<u32>()
            .map_err(|_| PsoCacheFileError::InvalidValue(name))
    };
    let parse_u64 = |name: &'static str| {
        required(name)?
            .parse::<u64>()
            .map_err(|_| PsoCacheFileError::InvalidValue(name))
    };
    let parse_hex_u64 = |name: &'static str| {
        let text = required(name)?.trim_start_matches("0x");
        u64::from_str_radix(text, 16).map_err(|_| PsoCacheFileError::InvalidValue(name))
    };
    let version = PsoCacheVersion {
        format: parse_u32("format")?,
        renderer: required("renderer")?.to_owned(),
        adapter_luid: required("adapter_luid")?.to_owned(),
        driver: required("driver")?.to_owned(),
        runtime: required("runtime")?.to_owned(),
        feature_level: required("feature_level")?.to_owned(),
        shader_model: required("shader_model")?.to_owned(),
        compiler: required("compiler")?.to_owned(),
    };
    let blob_len = parse_u64("blob_len")?;
    let blob_fnv = parse_hex_u64("blob_fnv")?;
    if blob.len() as u64 != blob_len {
        return Err(PsoCacheFileError::BlobLength {
            expected: blob_len,
            actual: blob.len() as u64,
        });
    }
    if fnv1a64(blob) != blob_fnv {
        return Err(PsoCacheFileError::BlobChecksum);
    }
    Ok(DecodedCacheFile {
        version,
        blob: blob.to_vec(),
    })
}

/// Compare a cached header with the current host tuple.
pub fn check_version(
    cached: &PsoCacheVersion,
    current: &PsoCacheVersion,
) -> Result<(), CacheVersionMismatch> {
    macro_rules! compare {
        ($field:literal, $cached:expr, $current:expr) => {
            if $cached != $current {
                return Err(CacheVersionMismatch {
                    field: $field,
                    cached: $cached.to_string(),
                    current: $current.to_string(),
                });
            }
        };
    }
    compare!("format", cached.format, current.format);
    compare!("renderer", cached.renderer, current.renderer);
    compare!("adapter_luid", cached.adapter_luid, current.adapter_luid);
    compare!("driver", cached.driver, current.driver);
    compare!("runtime", cached.runtime, current.runtime);
    compare!("feature_level", cached.feature_level, current.feature_level);
    compare!("shader_model", cached.shader_model, current.shader_model);
    compare!("compiler", cached.compiler, current.compiler);
    Ok(())
}

/// Read and validate a cache file without a device.
pub fn read_cache_file(
    path: &Path,
    current: &PsoCacheVersion,
    max_file_bytes: u64,
) -> CacheFileLoad {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return CacheFileLoad::Missing,
        Err(error) => {
            return CacheFileLoad::Incompatible {
                reason: format!("cannot read metadata: {error}"),
                kind: IncompatibleKind::Io,
            };
        }
    };
    let upper_bound = max_file_bytes.saturating_add(MAX_HEADER_BYTES as u64);
    if metadata.len() > upper_bound {
        return CacheFileLoad::Incompatible {
            reason: format!(
                "file is {} bytes, over the {} byte cap",
                metadata.len(),
                max_file_bytes
            ),
            kind: IncompatibleKind::Corrupt,
        };
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return CacheFileLoad::Incompatible {
                reason: format!("cannot read: {error}"),
                kind: IncompatibleKind::Io,
            };
        }
    };
    match decode_cache_file(&bytes) {
        Ok(decoded) => {
            if decoded.blob.len() as u64 > max_file_bytes {
                return CacheFileLoad::Incompatible {
                    reason: format!(
                        "blob is {} bytes, over the {} byte cap",
                        decoded.blob.len(),
                        max_file_bytes
                    ),
                    kind: IncompatibleKind::Corrupt,
                };
            }
            match check_version(&decoded.version, current) {
                Ok(()) => CacheFileLoad::Loaded {
                    version: decoded.version,
                    blob: decoded.blob,
                },
                Err(mismatch) => CacheFileLoad::Incompatible {
                    reason: mismatch.to_string(),
                    kind: IncompatibleKind::VersionMismatch,
                },
            }
        }
        Err(error) => CacheFileLoad::Incompatible {
            reason: error.to_string(),
            kind: IncompatibleKind::Corrupt,
        },
    }
}

fn create_library(
    device1: &ID3D12Device1,
    blob: &[u8],
) -> windows::core::Result<ID3D12PipelineLibrary> {
    // SAFETY: the caller keeps `blob` alive for the library's entire lifetime; the API does not
    // copy it. The device is live.
    unsafe { device1.CreatePipelineLibrary::<ID3D12PipelineLibrary>(blob) }
}

fn is_stale_library(hr: Hr) -> bool {
    hr == E_INVALIDARG.0 as u32
        || hr == D3D12_ERROR_ADAPTER_NOT_FOUND.0 as u32
        || hr == D3D12_ERROR_DRIVER_VERSION_MISMATCH.0 as u32
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(CACHE_FILE_NAME);
    let temp = path.with_file_name(format!(
        "{name}.tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Same volume, so this is the portable atomic-replace pair on Windows
        // (`MoveFileExW(MOVEFILE_REPLACE_EXISTING)` under std::fs::rename).
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn invalidate_file(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {
            counter!("gpu.pso_cache.invalidated.removed").inc();
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => diag!(
            Level::Warn,
            "[dx12-pso] could not delete {}: {error}; the next flush will replace it",
            path.display()
        ),
    }
}

fn should_flush(total_stores: u64, stores_since_flush: u32, config: &PsoCacheConfig) -> bool {
    total_stores <= u64::from(config.eager_flushes)
        || stores_since_flush >= config.flush_interval.max(1)
}

fn enabled_from_env_value(value: Option<&str>) -> bool {
    match value {
        Some(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
        None => DEFAULT_ENABLED,
    }
}

fn default_cache_root(local_app_data: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let root = local_app_data?;
    if root.is_empty() {
        return None;
    }
    Some(PathBuf::from(root).join("RedstoneRender").join("pso-cache"))
}

fn renderer_build_id() -> String {
    let base = concat!(env!("CARGO_PKG_NAME"), "-", env!("CARGO_PKG_VERSION"));
    match option_env!("REDSTONE_BUILD_ID") {
        Some(build) if !build.is_empty() => format!("{base}+{build}"),
        _ => format!("{base}+dev"),
    }
}

fn driver_version(adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1) -> String {
    // SAFETY: `adapter` is the live DXGI adapter bound to the device; the IID is a static
    // interface identifier and the out-parameter is an owned LARGE_INTEGER value.
    match unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) } {
        Ok(version) => {
            let value = version as u64;
            let high = (value >> 32) as u32;
            let low = value as u32;
            format!(
                "{}.{}.{}.{}",
                high >> 16,
                high & 0xFFFF,
                low >> 16,
                low & 0xFFFF
            )
        }
        Err(_) => "unknown".to_owned(),
    }
}

fn system_file_version(names: &[&str]) -> String {
    for name in names {
        let path = loaded_module_path(name)
            .or_else(|| system_directory().map(|directory| directory.join(name)));
        if let Some(path) = path
            && let Some(version) = file_version_text(&path)
        {
            return version;
        }
    }
    "unknown".to_owned()
}

fn loaded_module_path(name: &str) -> Option<PathBuf> {
    let wide = wide_str(name);
    // SAFETY: `wide` is NUL-terminated; the module handle is borrowed, not owned.
    let module = unsafe { GetModuleHandleW(PCWSTR(wide.as_ptr())) }.ok()?;
    let mut buffer = vec![0u16; 32 * 1024];
    // SAFETY: `buffer` is a writable slice and the module handle is live.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

fn system_directory() -> Option<PathBuf> {
    let mut buffer = vec![0u16; 1024];
    // SAFETY: `buffer` is a writable slice; the return value is the number of UTF-16 units
    // written, excluding the NUL.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

fn file_version_text(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated; the two calls follow the documented
    // GetFileVersionInfoSize/GetFileVersionInfo contract and `block` is sized from the first.
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(
            PCWSTR(wide.as_ptr()),
            None,
            size,
            block.as_mut_ptr().cast::<c_void>(),
        )
        .ok()?;
        let mut value: *mut c_void = std::ptr::null_mut();
        let mut value_len = 0u32;
        let root = [u16::from(b'\\'), 0];
        if !VerQueryValueW(
            block.as_ptr().cast::<c_void>(),
            PCWSTR(root.as_ptr()),
            &mut value,
            &mut value_len,
        )
        .as_bool()
        {
            return None;
        }
        if value.is_null() || (value_len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let info = &*value.cast::<VS_FIXEDFILEINFO>();
        if info.dwSignature != FILE_VERSION_SIGNATURE {
            return None;
        }
        Some(format!(
            "{}.{}.{}.{}",
            info.dwFileVersionMS >> 16,
            info.dwFileVersionMS & 0xFFFF,
            info.dwFileVersionLS >> 16,
            info.dwFileVersionLS & 0xFFFF
        ))
    }
}

fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn header_safe(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '\n' | '\r' => '_',
            other => other,
        })
        .collect()
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    for byte in bytes {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME);
    }
    hash
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{ColorTargetDescription, GraphicsPipelineDesc, PipelineKey};
    use crate::resource::GpuFormat;

    fn version(luid: &str) -> PsoCacheVersion {
        PsoCacheVersion {
            format: CACHE_FORMAT_VERSION,
            renderer: "redstone-gpu-0.1.0+test".to_owned(),
            adapter_luid: luid.to_owned(),
            driver: "31.0.24031.1005".to_owned(),
            runtime: "10.0.26100.1".to_owned(),
            feature_level: "12_2".to_owned(),
            shader_model: "6.8".to_owned(),
            compiler: "10.0.26100.1".to_owned(),
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        // `renderer/target` is build output (gitignored) and writable under test sandboxes;
        // the system temp directory is not guaranteed to be (see cmd.rs's validation-tail test).
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/pso-cache-tests")
            .join(format!(
                "{}-{}-{}",
                std::process::id(),
                label,
                TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("temp dir {}: {error}", dir.display()));
        dir
    }

    #[test]
    fn cache_file_round_trips_the_version_and_blob() {
        let current = version("12345678000000AB");
        let blob = vec![0u8, 1, 2, 3, 255, 128, 7];
        let encoded = encode_cache_file(&current, &blob);
        let decoded = decode_cache_file(&encoded).expect("decode");
        assert_eq!(decoded.version, current);
        assert_eq!(decoded.blob, blob);
        check_version(&decoded.version, &current).expect("same version");
    }

    #[test]
    fn cache_file_rejects_a_corrupt_blob() {
        let current = version("12345678000000AB");
        let mut encoded = encode_cache_file(&current, &[1, 2, 3, 4]);
        let last = encoded.len() - 1;
        encoded[last] ^= 0xFF;
        assert_eq!(
            decode_cache_file(&encoded),
            Err(PsoCacheFileError::BlobChecksum)
        );
    }

    #[test]
    fn cache_file_rejects_truncated_and_tampered_headers() {
        let current = version("12345678000000AB");
        let encoded = encode_cache_file(&current, &[9, 8, 7]);
        // No terminator.
        assert!(matches!(
            decode_cache_file(&encoded[..20]),
            Err(PsoCacheFileError::MissingField("header terminator"))
        ));
        // Bad magic.
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert_eq!(
            decode_cache_file(&bad_magic),
            Err(PsoCacheFileError::BadMagic)
        );
        // A field edit without re-checksumming is caught before any field is trusted.
        let text = String::from_utf8(encoded).expect("ascii");
        let tampered = text.replacen("format=1", "format=2", 1).into_bytes();
        assert_eq!(
            decode_cache_file(&tampered),
            Err(PsoCacheFileError::HeaderChecksum)
        );
    }

    #[test]
    fn cache_file_rejects_a_blob_length_claim_that_does_not_match() {
        let current = version("12345678000000AB");
        let mut encoded = encode_cache_file(&current, &[1, 2, 3]);
        // Re-encode with a body that claims four bytes but carries three.
        let text = String::from_utf8(encoded.clone()).expect("ascii");
        let body = text
            .split_once("blob_len=3")
            .expect("blob_len field")
            .0
            .to_owned();
        let fields = [
            ("format", current.format.to_string()),
            ("renderer", current.renderer.clone()),
            ("adapter_luid", current.adapter_luid.clone()),
            ("driver", current.driver.clone()),
            ("runtime", current.runtime.clone()),
            ("feature_level", current.feature_level.clone()),
            ("shader_model", current.shader_model.clone()),
            ("compiler", current.compiler.clone()),
            ("blob_len", "4".to_owned()),
            ("blob_fnv", format!("{:016x}", fnv1a64(&[1, 2, 3]))),
        ];
        let body_text = fields
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("\n");
        let checksum = fnv1a64(body_text.as_bytes());
        let rebuilt = format!("RRPSO1\n{body_text}\nheader_fnv={checksum:016x}\n\n");
        encoded.clear();
        encoded.extend_from_slice(rebuilt.as_bytes());
        encoded.extend_from_slice(&[1, 2, 3]);
        let _ = body;
        assert_eq!(
            decode_cache_file(&encoded),
            Err(PsoCacheFileError::BlobLength {
                expected: 4,
                actual: 3
            })
        );
    }

    #[test]
    fn version_mismatch_names_each_affected_field() {
        let base = version("12345678000000AB");
        let cases: [(&str, PsoCacheVersion); 8] = [
            (
                "format",
                PsoCacheVersion {
                    format: 2,
                    ..base.clone()
                },
            ),
            (
                "renderer",
                PsoCacheVersion {
                    renderer: "different".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "adapter_luid",
                PsoCacheVersion {
                    adapter_luid: "FFFFFFFFFFFFFFFF".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "driver",
                PsoCacheVersion {
                    driver: "32.0.0.0".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "runtime",
                PsoCacheVersion {
                    runtime: "10.0.1.0".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "feature_level",
                PsoCacheVersion {
                    feature_level: "12_1".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "shader_model",
                PsoCacheVersion {
                    shader_model: "6.7".to_owned(),
                    ..base.clone()
                },
            ),
            (
                "compiler",
                PsoCacheVersion {
                    compiler: "9.9.9.9".to_owned(),
                    ..base.clone()
                },
            ),
        ];
        for (field, changed) in cases {
            let mismatch = check_version(&base, &changed).expect_err(field);
            assert_eq!(mismatch.field, field);
        }
        check_version(&base, &base).expect("identical versions");
    }

    #[test]
    fn read_cache_file_reports_missing_loaded_mismatched_and_corrupt() {
        let dir = temp_dir("read");
        let path = dir.join(CACHE_FILE_NAME);
        let current = version("12345678000000AB");
        assert!(matches!(
            read_cache_file(&path, &current, DEFAULT_MAX_FILE_BYTES),
            CacheFileLoad::Missing
        ));

        fs::write(&path, encode_cache_file(&current, &[1, 2, 3])).expect("write cache");
        match read_cache_file(&path, &current, DEFAULT_MAX_FILE_BYTES) {
            CacheFileLoad::Loaded { version, blob } => {
                assert_eq!(version, current);
                assert_eq!(blob, vec![1, 2, 3]);
            }
            other => panic!("expected Loaded, got {other:?}"),
        }

        let other = PsoCacheVersion {
            driver: "different".to_owned(),
            ..current.clone()
        };
        fs::write(&path, encode_cache_file(&other, &[1, 2, 3])).expect("write cache");
        match read_cache_file(&path, &current, DEFAULT_MAX_FILE_BYTES) {
            CacheFileLoad::Incompatible { kind, reason } => {
                assert_eq!(kind, IncompatibleKind::VersionMismatch);
                assert!(reason.contains("driver"));
            }
            other => panic!("expected Incompatible, got {other:?}"),
        }

        fs::write(&path, b"RRPSO1\nbroken\n\n").expect("write corrupt cache");
        match read_cache_file(&path, &current, DEFAULT_MAX_FILE_BYTES) {
            CacheFileLoad::Incompatible { kind, .. } => {
                assert_eq!(kind, IncompatibleKind::Corrupt);
            }
            other => panic!("expected Incompatible, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_file_size_cap_is_enforced_before_the_blob_is_used() {
        let dir = temp_dir("cap");
        let path = dir.join(CACHE_FILE_NAME);
        let current = version("12345678000000AB");
        fs::write(&path, encode_cache_file(&current, &[0u8; 4096])).expect("write cache");
        match read_cache_file(&path, &current, 1024) {
            CacheFileLoad::Incompatible { kind, .. } => {
                assert_eq!(kind, IncompatibleKind::Corrupt);
            }
            other => panic!("expected cap rejection, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_replaces_the_target_and_leaves_no_temp_file() {
        let dir = temp_dir("atomic");
        let path = dir.join(CACHE_FILE_NAME);
        atomic_write(&path, b"first").expect("first write");
        assert_eq!(fs::read(&path).expect("read"), b"first");
        atomic_write(&path, b"second").expect("second write");
        assert_eq!(fs::read(&path).expect("read"), b"second");
        let names: Vec<String> = fs::read_dir(&dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec![CACHE_FILE_NAME.to_owned()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flush_policy_is_eager_then_interval_based() {
        let config = PsoCacheConfig {
            eager_flushes: 3,
            flush_interval: 5,
            ..PsoCacheConfig::default()
        };
        assert!(should_flush(1, 1, &config), "first store");
        assert!(should_flush(3, 1, &config), "last eager store");
        assert!(!should_flush(4, 1, &config), "inside the interval");
        assert!(should_flush(4, 5, &config), "interval reached");
        // A zero interval still makes progress on every store instead of never flushing.
        let never = PsoCacheConfig {
            eager_flushes: 0,
            flush_interval: 0,
            ..PsoCacheConfig::default()
        };
        assert!(should_flush(1, 1, &never));
    }

    #[test]
    fn the_cache_is_opt_in_by_default_and_the_env_switch_round_trips() {
        assert!(
            !enabled_from_env_value(None),
            "shipped default is in-memory"
        );
        assert!(!enabled_from_env_value(Some("0")));
        assert!(!enabled_from_env_value(Some("false")));
        assert!(!enabled_from_env_value(Some("off")));
        assert!(!enabled_from_env_value(Some("no")));
        assert!(enabled_from_env_value(Some("1")));
        assert!(enabled_from_env_value(Some("TRUE")));
        assert!(enabled_from_env_value(Some("on")));
    }

    #[test]
    fn graphics_library_names_are_stable_and_depth_variant_specific() {
        let rgba8 = GpuFormat::try_new(6).expect("RGBA8");
        let base = GraphicsPipelineDesc::new(vec![1, 2, 3, 4], vec![5, 6, 7, 8])
            .with_color_targets(vec![ColorTargetDescription::opaque(rgba8)]);
        let renamed = base.clone().with_name("world/terrain");
        let key = PipelineKey::of(&base);
        assert_eq!(
            graphics_library_name(key, true),
            graphics_library_name(PipelineKey::of(&renamed), true)
        );
        assert_ne!(
            graphics_library_name(key, true),
            graphics_library_name(key, false)
        );
        assert!(graphics_library_name(key, true).contains(&key.compact_hex()));
        assert_eq!(key.compact_hex().len(), 32);
        assert!(!key.compact_hex().contains(':'));
    }

    #[test]
    fn default_cache_root_is_per_user_and_absent_without_localappdata() {
        assert_eq!(default_cache_root(None), None);
        assert_eq!(default_cache_root(Some(std::ffi::OsString::new())), None);
        let root = default_cache_root(Some(std::ffi::OsString::from(
            "C:\\Users\\me\\AppData\\Local",
        )))
        .expect("cache root");
        assert_eq!(
            root,
            PathBuf::from("C:\\Users\\me\\AppData\\Local")
                .join("RedstoneRender")
                .join("pso-cache")
        );
        assert!(root.join(CACHE_FILE_NAME).ends_with(CACHE_FILE_NAME));
    }

    #[test]
    fn system_file_versions_are_readable_without_a_device() {
        // The runtime/compiler fields come from version resources, not from the D3D12 device.
        // This catches a broken GetFileVersionInfo path on the CPU test lane.
        let runtime = system_file_version(&["d3d12.dll"]);
        assert_ne!(runtime, "unknown", "d3d12.dll version resource");
        assert_eq!(
            runtime.split('.').count(),
            4,
            "version must be dotted-quad: {runtime}"
        );
        let compiler = system_file_version(&["d3dcompiler_47.dll"]);
        assert_ne!(compiler, "unknown", "d3dcompiler_47.dll version resource");
    }
}
