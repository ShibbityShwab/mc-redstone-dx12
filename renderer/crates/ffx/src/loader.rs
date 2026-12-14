//! Data-driven loader for the five signed Redstone DLLs (`PORTING-MANIFEST-ffx.md` §8).
//!
//! Search order, per DLL, ordered by **location first** and file name second:
//!
//! 1. every environment directory (`DX12_FSR4_DLL_DIR`, `DX12_NRC_DLL_DIR`,
//!    `DX12_FG_DLL_DIR`) for *all* accepted file names;
//! 2. the directory containing `dx12_mc.dll` (the installed `dx12mod/`) for all file names;
//!
//! There is **no** current-working-directory, `PATH` or `System32` candidate, and no opt-in that
//! adds one: the release installs the five signed DLLs, so a driver copy found on the system path
//! is a version skew, not a fallback (install QA finding F3). Only absolute directory overrides
//! are candidates; a relative override would be resolved against the process working directory
//! (the JVM's instance directory), which is exactly the planting vector this loader refuses.
//!
//! Every candidate is an **absolute path** and every load goes through [`load_library`]:
//! `LoadLibraryExW` with `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`, so the
//! module's own imports resolve from that module's directory and `System32` instead of the process
//! search order. The flags are scoped to the call: `SetDefaultDllDirectories`/`SetDllDirectory` are
//! deliberately never called, because this code runs inside the JVM and changing host DLL policy
//! would affect every other mod. After a successful load the loader reads the module's own path
//! back with `GetModuleFileNameW` and requires it to be the requested absolute path
//! ([`confirm_loaded_path`]); a mismatch is [`FfxError::LoadPathMismatch`] and the load is refused
//! (fail closed, no fall-through to another location). This is a **path-identity** check only: it
//! is not a signature, hash or version trust gate. Bundle hashing/Authenticode stay in the deploy
//! and release scripts (`docs/DLL-BUNDLE-NOTICES.md`).
//!
//! **Optional runtime pin.** With `DX12_FFX_TRUST=enforce|warn` (off by default) every existing
//! candidate is checked before `LoadLibraryExW` against the manifest embedded from
//! `docs/DLL-BUNDLE-NOTICES.md` §8: exact size, SHA-256 and four-part PE `VS_FIXEDFILEINFO`
//! version. The check is pure file I/O plus pure-Rust parsing ([`crate::trust`]): it never calls
//! the OS version-resource API (which takes the module-loader lock and may load libraries
//! internally) and never loads a module. Under `enforce` a mismatch is [`FfxError::Trust`] and
//! the load is refused without fall-through; under `warn` it is logged and the candidate loads.
//! The pin is off unless explicitly requested: it has no client startup proof yet.
//!
//! The loader also pre-loads the provider module from the same directory before the loader DLL is
//! asked for a context; the FFX loader resolves providers from already-loaded modules first, which
//! pins the provider to the signed binary this search order selected.
//!
//! HMODULEs are deliberately leaked (never `FreeLibrary`): the AMD backends keep worker threads
//! and unloading them during shutdown has crashed the host (`fsr4_upscale.cpp:1276-1277`).

#![allow(unsafe_code)] // LoadLibraryExW / GetModuleFileNameW / GetProcAddress are Win32 calls.

use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};
use std::ptr;

use redstone_diag::evidence;
use windows::Win32::Foundation::{HMODULE, MAX_PATH};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::System::Environment::GetEnvironmentVariableW;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Interface, PCWSTR};

use crate::FfxError;
use crate::api::{
    self, ConfigureDescGlobalDebug, CreateBackendDx12Desc, CreateContextDescDenoiser,
    CreateContextDescRadianceCache, CreateContextDescUpscale, CreateContextDescUpscaleVersion,
    FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG, FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12, FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE, FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE_VERSION, FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION,
    FFX_API_QUERY_DESC_TYPE_GET_VERSIONS, FFX_API_RETURN_OK, FFX_DENOISER_SIGNAL_NONE,
    FFX_DENOISER_VERSION, FFX_RADIANCECACHE_VERSION, FFX_UPSCALER_VERSION, FfxApiHeader,
    FfxContext, PfnFfxConfigure, PfnFfxCreateContext, PfnFfxDestroyContext, PfnFfxDispatch,
    PfnFfxQuery, QueryDescGetVersions, QueryGetProviderVersion,
};
use crate::guarded;
use crate::trust::{self, TrustCheck, TrustPolicy};

// ---------------------------------------------------------------------------------------------
// DLL specifications
// ---------------------------------------------------------------------------------------------

/// One signed Redstone binary and where the C++ hosts looked for it.
#[derive(Debug)]
pub struct DllSpec {
    /// Stable key used in logs/tests (`loader`, `upscaler`, …).
    pub key: &'static str,
    /// Environment variables consulted, in order (one per host that consumes the module).
    pub env_vars: &'static [&'static str],
    /// File names tried, in order. Only the loader has two (SDK 2.x name and the 1.x alias).
    pub file_names: &'static [&'static str],
    /// Exports resolved after load. Provider modules are preloaded, not entry-point hosts.
    pub required_exports: &'static [&'static str],
}

pub const LOADER_DLL: DllSpec = DllSpec {
    key: "loader",
    env_vars: &["DX12_FSR4_DLL_DIR", "DX12_NRC_DLL_DIR", "DX12_FG_DLL_DIR"],
    file_names: &["amd_fidelityfx_dx12.dll", "amd_fidelityfx_loader_dx12.dll"],
    required_exports: &[
        "ffxCreateContext",
        "ffxDestroyContext",
        "ffxQuery",
        "ffxDispatch",
    ],
};

pub const UPSCALER_DLL: DllSpec = DllSpec {
    key: "upscaler",
    env_vars: &["DX12_FSR4_DLL_DIR"],
    file_names: &["amd_fidelityfx_upscaler_dx12.dll"],
    required_exports: &[],
};

pub const FRAMEGEN_DLL: DllSpec = DllSpec {
    key: "framegen",
    // The FG host's own variable first; the FSR4 deployment directory is the shared fallback
    // because `deploy-dx12-26.4.ps1` copies all five signed DLLs beside `dx12_mc.dll`.
    env_vars: &["DX12_FG_DLL_DIR", "DX12_FSR4_DLL_DIR"],
    file_names: &["amd_fidelityfx_framegeneration_dx12.dll"],
    required_exports: &[],
};

pub const DENOISER_DLL: DllSpec = DllSpec {
    key: "denoiser",
    env_vars: &["DX12_FSR4_DLL_DIR"],
    file_names: &["amd_fidelityfx_denoiser_dx12.dll"],
    required_exports: &[],
};

pub const RADIANCECACHE_DLL: DllSpec = DllSpec {
    key: "radiancecache",
    env_vars: &["DX12_NRC_DLL_DIR", "DX12_FSR4_DLL_DIR"],
    file_names: &["amd_fidelityfx_radiancecache_dx12.dll"],
    required_exports: &[],
};

/// All five Redstone binaries, in dependency order. The loader is data-driven for all of them
/// even though W5.1 only wires the upscaler.
pub const REDSTONE_DLLS: [&DllSpec; 5] = [
    &LOADER_DLL,
    &UPSCALER_DLL,
    &FRAMEGEN_DLL,
    &DENOISER_DLL,
    &RADIANCECACHE_DLL,
];

/// Where one load candidate came from (kept for the error text and the tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Env(&'static str),
    ModuleDir,
}

/// One `LoadLibraryExW` attempt. Every candidate is an absolute path under a product directory
/// (an environment override or the `dx12_mc.dll` directory); a bare file name is never a candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub file_name: &'static str,
    pub path: String,
    pub kind: CandidateKind,
}

/// Build the search list for `spec` without touching the filesystem.
///
/// Candidates are ordered by **location** first (environment directories, then the module
/// directory) and by file name second. The previous file-name-first order let the bare
/// `amd_fidelityfx_dx12.dll` on `System32` win over
/// `$DX12_FSR4_DLL_DIR\amd_fidelityfx_loader_dx12.dll` (install QA finding F3); the system-path
/// step does not exist any more, so every returned path is absolute.
///
/// `env` is injected so the ordering is unit-testable; production passes
/// [`environment_value`]. A non-absolute override is skipped rather than resolved against the CWD.
/// Duplicate paths are removed.
pub fn candidates(
    spec: &DllSpec,
    env: &dyn Fn(&str) -> Option<String>,
    module_dir: Option<&Path>,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    let mut push = |candidate: Candidate| {
        let key = candidate.path.to_ascii_lowercase();
        if seen.iter().any(|existing| existing == &key) {
            return;
        }
        seen.push(key);
        out.push(candidate);
    };

    for var in spec.env_vars {
        let Some(dir) = env(var) else { continue };
        let dir = dir.trim_end_matches(['\\', '/']);
        // A relative override would be resolved against the process working directory - the
        // instance directory a planted same-named DLL can win from. Only absolute directories are
        // candidates; the invariant is enforced by `load_candidates` as well.
        if dir.is_empty() || !Path::new(dir).is_absolute() {
            continue;
        }
        for file_name in spec.file_names {
            push(Candidate {
                file_name,
                path: format!("{dir}\\{file_name}"),
                kind: CandidateKind::Env(var),
            });
        }
    }

    if let Some(dir) = module_dir {
        for file_name in spec.file_names {
            push(Candidate {
                file_name,
                path: dir.join(file_name).to_string_lossy().into_owned(),
                kind: CandidateKind::ModuleDir,
            });
        }
    }
    out
}

/// A loaded module. The HMODULE is never freed (see module docs).
pub struct Module {
    pub spec_key: &'static str,
    pub file_name: &'static str,
    pub path: String,
    /// The optional runtime-pin verdict (`None` when `DX12_FFX_TRUST` is off).
    pub trust: Option<TrustCheck>,
    handle: HMODULE,
}

impl Module {
    /// Resolve and load one DLL through the fixed search order.
    pub fn load(spec: &'static DllSpec) -> Result<Self, FfxError> {
        let module_dir = module_directory();
        let candidates = candidates(spec, &environment_value, module_dir.as_deref());
        Self::load_candidates(spec, &candidates)
    }

    /// Try each absolute candidate in order, confirming the loaded module's own path.
    ///
    /// A candidate that cannot be loaded advances to the next one (the final error names every
    /// candidate and is [`FfxError::DllNotFound`]). A candidate that **does** load but whose
    /// `GetModuleFileNameW` is not the requested absolute path is fatal: the process image does
    /// not match the install layout the search order describes, so trying another location would
    /// silently accept a module this loader never selected. It is a load-path check, not a
    /// signature/hash/version check.
    fn load_candidates(spec: &'static DllSpec, candidates: &[Candidate]) -> Result<Self, FfxError> {
        let policy = TrustPolicy::from_env();
        Self::load_candidates_with_policy(spec, candidates, policy)
    }

    /// Policy-explicit form of [`Self::load_candidates`], so unit tests can exercise `enforce`,
    /// `warn` and `off` without mutating process environment variables.
    ///
    /// When the policy is not `off`, an existing candidate is checked **before** the Windows
    /// loader is entered. The check is pure file I/O + pure-Rust PE parsing; there is no Win32
    /// call, no loader lock and no thread in the pre-load path.
    pub(crate) fn load_candidates_with_policy(
        spec: &'static DllSpec,
        candidates: &[Candidate],
        policy: TrustPolicy,
    ) -> Result<Self, FfxError> {
        let mut searched = Vec::new();
        for candidate in candidates {
            debug_assert!(
                Path::new(&candidate.path).is_absolute(),
                "every loader candidate must be an absolute path: {}",
                candidate.path
            );
            let mut trust_check = None;
            if policy != TrustPolicy::Off {
                let path = Path::new(&candidate.path);
                // A missing candidate advances to the next search location exactly as before.
                // Anything else (including an unreadable existing file) goes through the gate.
                let exists = match std::fs::metadata(path) {
                    Ok(metadata) => metadata.is_file(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                    Err(_) => true,
                };
                if exists {
                    match trust::check_candidate(spec, path, policy) {
                        Ok(check) => {
                            evidence(check.evidence_line());
                            if let Some(error) = check.fail_closed_error() {
                                return Err(error);
                            }
                            trust_check = Some(check);
                        }
                        Err(reason) => {
                            evidence(format!(
                                "[ffx-trust] {} '{}' could not be verified: {reason} \
                                 (policy={policy})",
                                spec.key,
                                path.display()
                            ));
                            if policy == TrustPolicy::Enforce {
                                return Err(FfxError::Trust {
                                    dll: spec.key,
                                    reason: format!(
                                        "'{}' could not be verified: {reason}",
                                        path.display()
                                    ),
                                });
                            }
                        }
                    }
                }
            }
            match load_library(&candidate.path) {
                Ok(handle) => {
                    let loaded = match confirm_loaded_path(spec, handle, Path::new(&candidate.path))
                    {
                        Ok(loaded) => loaded,
                        Err(error) => {
                            evidence(format!("[dx12-fsr] load rejected: {error}"));
                            return Err(error);
                        }
                    };
                    let via = match candidate.kind {
                        CandidateKind::Env(var) => format!("via {var}"),
                        CandidateKind::ModuleDir => "beside dx12_mc.dll".to_owned(),
                    };
                    evidence(format!("[dx12-fsr] loaded {} ({via})", candidate.path));
                    evidence(format!(
                        "[dx12-fsr] load path verified: '{}' == requested absolute path \
                         (LoadLibraryExW: DLL dir + System32 dependency search)",
                        loaded.display()
                    ));
                    return Ok(Self {
                        spec_key: spec.key,
                        file_name: candidate.file_name,
                        path: candidate.path.clone(),
                        trust: trust_check,
                        handle,
                    });
                }
                Err(error) => searched.push(format!("{} [{error}]", candidate.path)),
            }
        }
        Err(FfxError::DllNotFound {
            dll: spec.file_names[0],
            searched: searched.join(", "),
            env_hint: spec.env_vars.join("/"),
        })
    }

    /// `GetProcAddress` for one export (used by [`FfxLibrary`] and the version probe).
    fn export<T: Copy>(&self, name: &'static str) -> Result<T, FfxError> {
        let proc = resolve_export(self.handle, name).ok_or(FfxError::MissingExport {
            dll: self.file_name,
            export: name,
        })?;
        debug_assert_eq!(
            std::mem::size_of::<T>(),
            std::mem::size_of_val(&proc),
            "every FFX entry point is a plain function pointer"
        );
        // SAFETY: `T` is always one of the `PfnFfx*` aliases above, all `unsafe extern "system"`
        // function pointers; GetProcAddress returned a function address or None.
        Ok(unsafe { std::mem::transmute_copy(&proc) })
    }
}

/// Probe every Redstone DLL through the production search order.
///
/// This is the W5.1 "loader finds all five DLLs" gate. It is only called by the GPU probe /
/// offline harness: the in-game path loads the loader and upscaler lazily, because preloading
/// 37 MB of providers for a disabled feature is exactly what the oracle avoided.
pub fn probe_redstone_dlls() -> Vec<(&'static str, Result<String, FfxError>)> {
    REDSTONE_DLLS
        .iter()
        .map(|spec| (spec.key, Module::load(spec).map(|module| module.path)))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// ffx-api loader + entry points
// ---------------------------------------------------------------------------------------------

/// The resolved ffx-api loader and its one preloaded provider module.
pub struct FfxLibrary {
    pub loader: Module,
    /// The effect provider this library was created for (`upscaler` or `framegen`). Preloading it
    /// pins provider resolution to the signed binary we found; the loader DLL would otherwise
    /// search its own directory.
    pub provider: Option<Module>,
    /// The spec the provider was loaded from (for log lines and error text).
    pub provider_spec: &'static DllSpec,
    pub configure: Option<PfnFfxConfigure>,
    create_context: PfnFfxCreateContext,
    destroy_context: PfnFfxDestroyContext,
    query: PfnFfxQuery,
    dispatch: PfnFfxDispatch,
}

impl FfxLibrary {
    /// Load the loader DLL, resolve the four required entry points, then preload the upscaler.
    ///
    /// A missing upscaler is not a load failure: `ffxCreateContext` reports
    /// `FFX_API_RETURN_NO_PROVIDER` and the runtime records an honest unavailable state.
    pub fn load() -> Result<Self, FfxError> {
        Self::load_for(&UPSCALER_DLL)
    }

    /// Load the same loader for Frame Generation and preload its provider.
    ///
    /// `ffxConfigure` is **required** here (unlike the upscaler): the FG host configures callbacks
    /// and the interpolation rect every frame (`amd_fg.cpp:2164-2213`), so a DLL without it is
    /// unusable and must fail at load instead of in the first frame.
    pub fn load_framegen() -> Result<Self, FfxError> {
        let library = Self::load_for(&FRAMEGEN_DLL)?;
        if library.configure.is_none() {
            return Err(FfxError::MissingExport {
                dll: library.loader.file_name,
                export: "ffxConfigure",
            });
        }
        Ok(library)
    }

    /// Load the loader DLL and preload the Ray Regeneration provider
    /// (`amd_fidelityfx_denoiser_dx12.dll`, expected file version 1.2.1).
    ///
    /// `ffxConfigure` is optional here, exactly like the frozen host
    /// (`fsr_ray_regeneration.cpp:415`): it is only used to route provider messages into the
    /// diagnostic sink. A loader without it still serves the denoiser.
    pub fn load_denoiser() -> Result<Self, FfxError> {
        let library = Self::load_for(&DENOISER_DLL)?;
        let provider_path = library
            .provider
            .as_ref()
            .map_or("(not preloaded)", |module| module.path.as_str());
        evidence(format!(
            "[rt-denoise] denoiser module preloaded: '{provider_path}' (expected provider 1.2.1)"
        ));
        evidence(format!(
            "[rt-denoise] ffx-api resolved (createContext/destroyContext/query/dispatch{})",
            if library.configure.is_some() {
                "/configure"
            } else {
                ""
            }
        ));
        Ok(library)
    }

    /// Load the loader DLL and preload the Radiance Caching provider
    /// (`amd_fidelityfx_radiancecache_dx12.dll`, expected provider version 0.9.0).
    ///
    /// This is the provider+loader pair the frozen host loads side by side
    /// (`nrc_gi.cpp:719-721`). `ffxConfigure` is optional, exactly like the oracle: it is only
    /// used to route the provider's messages ("Hello, NRC Create Context!") into the diagnostic
    /// sink before the context exists.
    pub fn load_radiancecache() -> Result<Self, FfxError> {
        let library = Self::load_for(&RADIANCECACHE_DLL)?;
        let provider_path = library
            .provider
            .as_ref()
            .map_or("(not preloaded)", |module| module.path.as_str());
        evidence(format!(
            "[dx12-nrc] radiance-cache module preloaded: '{provider_path}' (expected provider {} \
             / FFX_RADIANCECACHE_VERSION=0x{:08x})",
            api::radiance_cache_version_text(FFX_RADIANCECACHE_VERSION),
            FFX_RADIANCECACHE_VERSION
        ));
        evidence(format!(
            "[dx12-nrc] ffx-api resolved (createContext/destroyContext/query/dispatch{})",
            if library.configure.is_some() {
                "/configure"
            } else {
                ""
            }
        ));
        Ok(library)
    }

    /// Load the loader DLL and one effect provider through the data-driven search order.
    pub fn load_for(provider_spec: &'static DllSpec) -> Result<Self, FfxError> {
        let loader = Module::load(&LOADER_DLL)?;
        let create_context: PfnFfxCreateContext = loader.export("ffxCreateContext")?;
        let destroy_context: PfnFfxDestroyContext = loader.export("ffxDestroyContext")?;
        let query: PfnFfxQuery = loader.export("ffxQuery")?;
        let dispatch: PfnFfxDispatch = loader.export("ffxDispatch")?;
        let configure: Option<PfnFfxConfigure> = loader.export("ffxConfigure").ok();

        let provider = match Module::load(provider_spec) {
            Ok(module) => Some(module),
            // A provider that loaded from somewhere other than the candidate the search order
            // selected is a path-identity failure, not "not installed": propagating it keeps the
            // feature unavailable instead of letting `ffxCreateContext` map an unknown copy.
            // A provider refused by the optional runtime pin must never fall through to the
            // FFX loader's own directory search either.
            Err(error @ (FfxError::LoadPathMismatch { .. } | FfxError::Trust { .. })) => {
                return Err(error);
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-ffx] {} module not preloaded: {error}; ffxCreateContext will search \
                     the app/loader directories and may select a provider this loader did not",
                    provider_spec.key
                ));
                None
            }
        };

        let provider_path = provider
            .as_ref()
            .map_or("(not preloaded)", |module| module.path.as_str());
        if provider_spec.key == UPSCALER_DLL.key {
            // Keep the W5.2 evidence line byte-for-byte (FFX.md §7 quotes it).
            evidence(format!(
                "[dx12-fsr] ffx-api resolved: loader='{}' upscaler='{}' exports=createContext/\
                 destroyContext/query/dispatch{}",
                loader.path,
                provider_path,
                if configure.is_some() {
                    "/configure"
                } else {
                    ""
                }
            ));
        } else {
            evidence(format!(
                "[dx12-ffx] ffx-api resolved: loader='{}' {provider}='{}' exports=createContext/\
                 destroyContext/query/dispatch{}",
                loader.path,
                provider_path,
                if configure.is_some() {
                    "/configure"
                } else {
                    ""
                },
                provider = provider_spec.key
            ));
        }
        Ok(Self {
            loader,
            provider,
            provider_spec,
            configure,
            create_context,
            destroy_context,
            query,
            dispatch,
        })
    }

    /// `ffxQuery(FFX_API_QUERY_DESC_TYPE_GET_VERSIONS)`.
    ///
    /// The count call fills `outputCount`; the second call receives arrays whose names are
    /// pointers into provider memory, so every name is copied before returning.
    pub fn query_versions(&self, device: &ID3D12Device) -> Result<Vec<VersionInfo>, FfxError> {
        self.query_versions_for(FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE, device)
    }

    /// `ffxQuery(GetVersions)` for a specific create-descriptor type.
    ///
    /// Frame Generation has two independent providers: the effect
    /// (`FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION`) and the swapchain
    /// (`…SWAPCHAIN_FOR_HWND_DX12`). Both are queried by their own desc type.
    pub fn query_versions_for(
        &self,
        create_desc_type: u64,
        device: &ID3D12Device,
    ) -> Result<Vec<VersionInfo>, FfxError> {
        let mut count = 0u64;
        let mut descriptor = QueryDescGetVersions {
            header: FfxApiHeader {
                r#type: FFX_API_QUERY_DESC_TYPE_GET_VERSIONS,
                next: ptr::null_mut(),
            },
            create_desc_type,
            // `ID3D12Device` is a transparent wrapper; the provider needs the raw COM pointer,
            // not the address of the Rust wrapper (that mistake is an immediate AV).
            device: Interface::as_raw(device),
            output_count: &mut count,
            version_ids: ptr::null_mut(),
            version_names: ptr::null_mut(),
        };
        let mut code = unsafe { (self.query)(ptr::null_mut(), &mut descriptor.header) };
        if code != FFX_API_RETURN_OK {
            return Err(FfxError::Api {
                call: "ffxQuery(GetVersions count)",
                code,
                text: api::return_code_text(code),
            });
        }
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut ids = vec![0u64; count as usize];
        let mut names: Vec<*const c_char> = vec![ptr::null(); count as usize];
        descriptor.output_count = &mut count;
        descriptor.version_ids = ids.as_mut_ptr();
        descriptor.version_names = names.as_mut_ptr();
        code = unsafe { (self.query)(ptr::null_mut(), &mut descriptor.header) };
        if code != FFX_API_RETURN_OK {
            return Err(FfxError::Api {
                call: "ffxQuery(GetVersions ids/names)",
                code,
                text: api::return_code_text(code),
            });
        }
        Ok(ids
            .into_iter()
            .zip(names)
            .map(|(id, name)| VersionInfo {
                id,
                name: copy_c_string(name),
            })
            .collect())
    }

    /// `ffxQuery(FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION)` for a live context.
    pub fn provider_version(&self, context: FfxContext) -> Result<ProviderVersion, FfxError> {
        let mut descriptor = QueryGetProviderVersion {
            header: FfxApiHeader {
                r#type: FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION,
                next: ptr::null_mut(),
            },
            version_id: 0,
            version_name: ptr::null(),
        };
        let mut context = context;
        let code = unsafe { (self.query)(&mut context, &mut descriptor.header) };
        if code != FFX_API_RETURN_OK {
            return Err(FfxError::Api {
                call: "ffxQuery(GetProviderVersion)",
                code,
                text: api::return_code_text(code),
            });
        }
        // The frozen host accepts a null name and logs it as `(null)`
        // (`fsr_ray_regeneration.cpp:522-524`): the denoiser provider fills the id but leaves the
        // name pointer unset, so treating that as a failed query would hide a live context.
        Ok(ProviderVersion {
            id: descriptor.version_id,
            name: if descriptor.version_name.is_null() {
                "(null)".to_owned()
            } else {
                copy_c_string(descriptor.version_name)
            },
        })
    }

    /// The raw `ffxCreateContext` pointer, for [`crate::guarded::create_guarded`].
    pub(crate) fn create_context_pointer(&self) -> PfnFfxCreateContext {
        self.create_context
    }

    /// The raw `ffxQuery` pointer, for the frame-generation callback (which must not borrow the
    /// runtime from FFX's present thread).
    pub(crate) fn query_pointer(&self) -> PfnFfxQuery {
        self.query
    }

    /// `ffxConfigure` on a context (or on the global state when `context` is null).
    pub(crate) fn configure(
        &self,
        context: FfxContext,
        desc: *const FfxApiHeader,
    ) -> Result<(), FfxError> {
        let Some(configure) = self.configure else {
            return Err(FfxError::MissingExport {
                dll: self.loader.file_name,
                export: "ffxConfigure",
            });
        };
        // SAFETY: `desc` points at a live `repr(C)` descriptor supplied by the caller; the SDK
        // dereferences `context` only as an opaque handle.
        let code = unsafe {
            if context.is_null() {
                // Global configure (`ffxConfigureDescGlobalDebug`): the SDK wants a null context
                // pointer, not a pointer to a null handle.
                configure(ptr::null_mut(), desc)
            } else {
                let mut handle = context;
                configure(&mut handle, desc)
            }
        };
        if code == FFX_API_RETURN_OK {
            Ok(())
        } else {
            Err(FfxError::Api {
                call: "ffxConfigure",
                code,
                text: api::return_code_text(code),
            })
        }
    }

    /// `ffxQuery` on a live context.
    pub(crate) fn query_context(
        &self,
        context: FfxContext,
        desc: *mut FfxApiHeader,
    ) -> Result<(), FfxError> {
        if context.is_null() {
            return Err(FfxError::Argument {
                message: "ffxQuery needs a live context".to_owned(),
            });
        }
        let mut handle = context;
        // SAFETY: `desc` points at a live `repr(C)` query descriptor; the handle came from
        // `ffxCreateContext` on this library.
        let code = unsafe { (self.query)(&mut handle, desc) };
        if code == FFX_API_RETURN_OK {
            Ok(())
        } else {
            Err(FfxError::Api {
                call: "ffxQuery",
                code,
                text: api::return_code_text(code),
            })
        }
    }

    /// `ffxCreateContext` for the FSR4 upscaler.
    ///
    /// The descriptor chain is heap-allocated and returned with the context: the SDK contract
    /// says the pointers passed to `ffxCreateContext` must remain live until
    /// `ffxDestroyContext`. (The C++ oracle used stack descriptors; keeping them alive is a
    /// deliberate hardening, not a behavioural change.)
    pub fn create_upscale_context(
        &self,
        device: &ID3D12Device,
        max_render: (u32, u32),
        max_upscale: (u32, u32),
        flags: u32,
    ) -> Result<UpscaleContext, FfxError> {
        if max_render.0 == 0 || max_render.1 == 0 || max_upscale.0 == 0 || max_upscale.1 == 0 {
            return Err(FfxError::Argument {
                message: "ffxCreateContext: render/upscale size must be non-zero".to_owned(),
            });
        }
        let mut descs = Box::new(UpscaleContextDescs {
            upscale: CreateContextDescUpscale {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE,
                    next: ptr::null_mut(),
                },
                flags,
                max_render_size: api::FfxApiDimensions2D {
                    width: max_render.0,
                    height: max_render.1,
                },
                max_upscale_size: api::FfxApiDimensions2D {
                    width: max_upscale.0,
                    height: max_upscale.1,
                },
                fp_message: Some(message_callback),
            },
            version: CreateContextDescUpscaleVersion {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE_VERSION,
                    next: ptr::null_mut(),
                },
                version: FFX_UPSCALER_VERSION,
            },
            backend: CreateBackendDx12Desc {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12,
                    next: ptr::null_mut(),
                },
                device: Interface::as_raw(device),
            },
        });
        // Compute the child pointers after the Box allocation: the descs never move again.
        let version =
            &mut descs.version as *mut CreateContextDescUpscaleVersion as *mut FfxApiHeader;
        let backend = &mut descs.backend as *mut CreateBackendDx12Desc as *mut FfxApiHeader;
        descs.upscale.header.next = version;
        descs.version.header.next = backend;

        // SAFETY: `descs` is heap-allocated, fully initialised and owned by the returned context;
        // the guarded create catches a provider fault instead of losing the client, exactly like
        // the FG/RR/NRC paths (`guarded.rs` module contract).
        let raw = unsafe { guarded::create_guarded(self, &mut descs.upscale.header) }?;
        let provider = self.provider_version(raw).ok();
        Ok(UpscaleContext {
            raw,
            _descs: descs,
            max_render,
            max_upscale,
            flags,
            provider,
        })
    }

    /// `ffxCreateContext(ffxCreateContextDescDenoiser)` for Ray Regeneration.
    ///
    /// The descriptor chain is heap-allocated and owned by the returned [`DenoiserContext`]:
    /// `ffx_denoiser.h` keeps `maxRenderSize`/`signalFlags` live for the context's lifetime, and
    /// changing either requires a fresh context (the caller must wait for the GPU to idle first).
    ///
    /// `signal_flags` is the *fallback* contract (dominant light visibility by default in the
    /// frozen host). The shipped direct-diffuse route adds `DIRECT_DIFFUSE` only once the shared
    /// G-buffer exists; that switch is a context recreate, not a dispatch flag.
    pub fn create_denoiser_context(
        &self,
        device: &ID3D12Device,
        max_render: (u32, u32),
        signal_flags: u32,
        flags: u32,
    ) -> Result<DenoiserContext, FfxError> {
        if max_render.0 == 0 || max_render.1 == 0 {
            return Err(FfxError::Argument {
                message: "ffxCreateContext: denoiser maxRenderSize must be non-zero".to_owned(),
            });
        }
        if signal_flags == FFX_DENOISER_SIGNAL_NONE {
            return Err(FfxError::Argument {
                message: "ffxCreateContext: denoiser needs at least one signal flag".to_owned(),
            });
        }
        let mut descs = Box::new(DenoiserContextDescs {
            denoiser: CreateContextDescDenoiser {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER,
                    next: ptr::null_mut(),
                },
                version: FFX_DENOISER_VERSION,
                max_render_size: api::FfxApiDimensions2D {
                    width: max_render.0,
                    height: max_render.1,
                },
                signal_flags,
                checkerboard_signal_flags: FFX_DENOISER_SIGNAL_NONE,
                flags,
            },
            backend: CreateBackendDx12Desc {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12,
                    next: ptr::null_mut(),
                },
                device: Interface::as_raw(device),
            },
        });
        // Compute child pointers after the Box allocation; the descs never move again.
        let backend = &mut descs.backend as *mut CreateBackendDx12Desc as *mut FfxApiHeader;
        descs.denoiser.header.next = backend;

        // SAFETY: `descs` is heap-allocated, fully initialised and owned by the returned context;
        // the guarded create catches a provider fault instead of losing the client.
        let raw = unsafe { guarded::create_guarded(self, &mut descs.denoiser.header) }?;
        let provider = match self.provider_version(raw) {
            Ok(provider) => Some(provider),
            Err(error) => {
                evidence(format!(
                    "[rt-denoise] ffxQuery(GetProviderVersion) failed after create: {error}"
                ));
                None
            }
        };
        Ok(DenoiserContext {
            raw,
            _descs: descs,
            max_render,
            signal_flags,
            flags,
            provider,
        })
    }

    /// `ffxCreateContext(ffxCreateContextDescRadianceCache)` for NRC 0.9.0.
    ///
    /// The descriptor chain is heap-allocated and owned by the returned context: `ffx_api.h:131`
    /// requires "pointers passed in desc must remain live until ffxDestroyContext". Creation is
    /// guarded because a provider fault must become a typed error (the same rule as every other
    /// context in this crate).
    ///
    /// `flags` is **0** in production: the frozen host ran both backends on this GPU and did not
    /// force WMMA (`nrc_gi.cpp:752`). The capacity arguments are baked into the provider's
    /// internal budgets and cannot change for the context's lifetime.
    pub fn create_radiance_cache_context(
        &self,
        device: &ID3D12Device,
        max_inference_samples: u32,
        max_training_samples: u32,
        flags: u32,
    ) -> Result<RadianceCacheContext, FfxError> {
        create_radiance_cache_context_raw(
            self.create_context_pointer(),
            device,
            max_inference_samples,
            max_training_samples,
            flags,
        )
    }

    /// Route one effect's provider messages into the diagnostic sink
    /// (`ffxConfigureDescGlobalDebug`, `effect_id` is e.g. [`FFX_API_EFFECT_ID_DENOISER`]).
    pub fn configure_global_debug(&self, effect_id: u64) -> Result<(), FfxError> {
        let desc = ConfigureDescGlobalDebug {
            header: FfxApiHeader {
                r#type: FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG,
                next: ptr::null_mut(),
            },
            effect_id,
            fp_message: Some(message_callback),
            debug_level: FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE,
        };
        self.configure(ptr::null_mut(), &desc.header)
    }

    /// `ffxDestroyContext`. The caller must have waited for the GPU to idle first.
    pub fn destroy_context(&self, context: &mut FfxContext) {
        if context.is_null() {
            return;
        }
        let code = unsafe { (self.destroy_context)(context, ptr::null()) };
        if code != FFX_API_RETURN_OK {
            evidence(format!(
                "[dx12-fsr] ffxDestroyContext returned {} ({code})",
                api::return_code_text(code)
            ));
        }
        *context = ptr::null_mut();
    }

    /// Destroy a typed upscaler context (drops the retained descriptor chain afterwards).
    pub fn destroy_upscale_context(&self, context: &mut UpscaleContext) {
        self.destroy_context(&mut context.raw);
    }

    /// Destroy a typed denoiser context (the retained descriptor chain drops afterwards).
    pub fn destroy_denoiser_context(&self, context: &mut DenoiserContext) {
        self.destroy_context(&mut context.raw);
    }

    /// Destroy a typed radiance-cache context (the retained descriptor chain drops afterwards).
    pub fn destroy_radiance_cache_context(&self, context: &mut RadianceCacheContext) {
        self.destroy_context(&mut context.raw);
    }

    /// The raw `ffxDispatch` pointer, for [`crate::guarded::dispatch_guarded`].
    pub(crate) fn dispatch_pointer(&self) -> PfnFfxDispatch {
        self.dispatch
    }
}

/// One context created by [`FfxLibrary::create_upscale_context`].
pub struct UpscaleContext {
    raw: FfxContext,
    /// Kept alive for the entire context lifetime (SDK header contract).
    _descs: Box<UpscaleContextDescs>,
    pub max_render: (u32, u32),
    pub max_upscale: (u32, u32),
    pub flags: u32,
    pub provider: Option<ProviderVersion>,
}

/// One Ray Regeneration context created by [`FfxLibrary::create_denoiser_context`].
pub struct DenoiserContext {
    raw: FfxContext,
    /// Kept alive for the entire context lifetime (SDK header contract).
    _descs: Box<DenoiserContextDescs>,
    pub max_render: (u32, u32),
    pub signal_flags: u32,
    pub flags: u32,
    pub provider: Option<ProviderVersion>,
}

impl DenoiserContext {
    pub fn raw(&self) -> FfxContext {
        self.raw
    }

    /// `true` when the context can serve this render size with its current signal set.
    pub fn covers(&self, render: (u32, u32)) -> bool {
        self.max_render.0 >= render.0 && self.max_render.1 >= render.1
    }
}

struct DenoiserContextDescs {
    denoiser: CreateContextDescDenoiser,
    backend: CreateBackendDx12Desc,
}

/// One Radiance Caching (NRC 0.9.0) context created by
/// [`FfxLibrary::create_radiance_cache_context`] or by the worker-thread variant
/// [`create_radiance_cache_context_raw`].
///
/// The context owns the heap descriptor chain for its whole lifetime (`ffx_api.h:131`). It is not
/// `Send` on its own because it holds raw pointers; the runtime that creates it on a worker thread
/// wraps the delivery in a documented `unsafe impl Send` (the provider handle is only used after
/// the receiving thread takes ownership, exactly like the frozen host's worker create).
pub struct RadianceCacheContext {
    raw: FfxContext,
    _descs: Box<RadianceCacheContextDescs>,
    /// One COM reference to the device the context was created on: the retained backend
    /// descriptor holds a raw `ID3D12Device*`, and `ffx_api.h:131` keeps every create-descriptor
    /// pointer live until `ffxDestroyContext`. Holding the reference here means the pointer cannot
    /// dangle when the creating worker thread exits.
    _device: ID3D12Device,
    pub max_inference_samples: u32,
    pub max_training_samples: u32,
    pub flags: u32,
}

impl RadianceCacheContext {
    pub fn raw(&self) -> FfxContext {
        self.raw
    }

    /// The provider bakes its dispatch budgets in at create time, so a render size that needs more
    /// records than either capacity cannot be served by this context
    /// (`nrc_gi.cpp:1054-1063`).
    pub fn covers(&self, inference: u32, training: u32) -> bool {
        self.max_inference_samples >= inference && self.max_training_samples >= training
    }
}

struct RadianceCacheContextDescs {
    radiance_cache: CreateContextDescRadianceCache,
    backend: CreateBackendDx12Desc,
}

/// Build the NRC 0.9.0 descriptor chain and create the context under the SEH guard.
///
/// Split from [`FfxLibrary::create_radiance_cache_context`] because the first create in a process
/// compiles the provider's unrolled kernels and costs ~20 s (`nrc_gi.cpp:942-977`): the runtime
/// runs it on a worker thread, which only has the resolved `ffxCreateContext` pointer and the raw
/// `ID3D12Device` address, not a borrow of the library.
pub(crate) fn create_radiance_cache_context_raw(
    create: PfnFfxCreateContext,
    device: &ID3D12Device,
    max_inference_samples: u32,
    max_training_samples: u32,
    flags: u32,
) -> Result<RadianceCacheContext, FfxError> {
    if max_inference_samples == 0 || max_training_samples == 0 {
        return Err(FfxError::Argument {
            message: "ffxCreateContext: NRC sample counts must be non-zero".to_owned(),
        });
    }
    let device_ref = device.clone();
    let mut descs = Box::new(RadianceCacheContextDescs {
        radiance_cache: CreateContextDescRadianceCache {
            header: FfxApiHeader {
                r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE,
                next: ptr::null_mut(),
            },
            flags,
            version: FFX_RADIANCECACHE_VERSION,
            max_inference_sample_count: max_inference_samples,
            max_training_sample_count: max_training_samples,
        },
        backend: CreateBackendDx12Desc {
            header: FfxApiHeader {
                r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12,
                next: ptr::null_mut(),
            },
            device: Interface::as_raw(&device_ref),
        },
    });
    // Compute the child pointer after the Box allocation: the descs never move again.
    let backend = &mut descs.backend as *mut CreateBackendDx12Desc as *mut FfxApiHeader;
    descs.radiance_cache.header.next = backend;
    let started = std::time::Instant::now();
    // SAFETY: `descs` is heap-allocated, fully initialised and owned by the returned context; the
    // guarded create turns a provider fault into `ContextCreateCrashed`.
    let raw = unsafe { guarded::create_guarded_raw(create, &mut descs.radiance_cache.header) }?;
    evidence(format!(
        "[dx12-nrc] ffxCreateContext -> OK (rc=0) in {:.1} ms maxInferenceSamples={} \
         maxTrainingSamples={} version=0x{:08x} ({}) flags=0x{:x} (no WMMA force)",
        started.elapsed().as_secs_f64() * 1000.0,
        max_inference_samples,
        max_training_samples,
        FFX_RADIANCECACHE_VERSION,
        api::radiance_cache_version_text(FFX_RADIANCECACHE_VERSION),
        flags
    ));
    Ok(RadianceCacheContext {
        raw,
        _descs: descs,
        _device: device_ref,
        max_inference_samples,
        max_training_samples,
        flags,
    })
}

impl UpscaleContext {
    pub fn raw(&self) -> FfxContext {
        self.raw
    }

    pub fn covers(&self, render: (u32, u32), upscale: (u32, u32)) -> bool {
        self.max_render.0 >= render.0
            && self.max_render.1 >= render.1
            && self.max_upscale.0 >= upscale.0
            && self.max_upscale.1 >= upscale.1
    }
}

// The descs are only read by the provider through the context; they are never dereferenced from
// Rust after creation.
struct UpscaleContextDescs {
    upscale: CreateContextDescUpscale,
    version: CreateContextDescUpscaleVersion,
    backend: CreateBackendDx12Desc,
}

/// One version reported by `ffxQuery(GetVersions)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionInfo {
    pub id: u64,
    pub name: String,
}

/// The provider that actually served a context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderVersion {
    pub id: u64,
    pub name: String,
}

/// Format a provider id the way the C++ log lines did.
pub fn provider_id_text(id: u64) -> String {
    format!("0x{id:016x}")
}

/// One-line list of the versions a device reports.
pub fn versions_text(versions: &[VersionInfo]) -> String {
    versions
        .iter()
        .map(|version| format!("{}[id={}]", version.name, provider_id_text(version.id)))
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------------------------
// Win32 helpers
// ---------------------------------------------------------------------------------------------

extern "system" fn message_callback(kind: u32, message: *const u16) {
    if message.is_null() {
        return;
    }
    let mut len = 0usize;
    // SAFETY: the provider passes a null-terminated wide string; cap the scan so a malformed
    // pointer cannot turn logging into an infinite loop.
    while len < 4096 && unsafe { *message.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the first `len` UTF-16 units were just read from the provider's buffer.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(message, len) });
    if kind == api::FFX_API_MESSAGE_TYPE_ERROR {
        evidence(format!("[dx12-fsr] ffx error: {text}"));
    } else {
        evidence(format!("[dx12-fsr] ffx warning: {text}"));
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `LoadLibraryExW` with dependency resolution pinned to this DLL's directory and `System32`.
///
/// The flags apply to this one load (and the module's transitive imports), not to the process:
/// `SetDefaultDllDirectories` would change the host JVM's DLL policy for every other mod, so the
/// loader never calls it. `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR` requires the fully-qualified path
/// that every [`Candidate`] carries; a bare name would be searched in `System32` only.
fn load_library(path: &str) -> Result<HMODULE, u32> {
    let name = wide(path);
    // SAFETY: `name` is a null-terminated UTF-16 buffer that outlives the call.
    match unsafe {
        LoadLibraryExW(
            PCWSTR::from_raw(name.as_ptr()),
            None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    } {
        Ok(handle) => Ok(handle),
        // SAFETY: GetLastError has no preconditions; it reads the calling thread's last error.
        Err(_) => Err(unsafe { windows::Win32::Foundation::GetLastError().0 }),
    }
}

/// `GetModuleFileNameW` for a live `HMODULE`, growing the buffer until the path fits.
///
/// Returns `None` when the path cannot be read (an invalid handle, or a path longer than the
/// 32,767 UTF-16 unit Windows maximum). A truncated read is retried with a larger buffer rather
/// than accepted, so the returned path is never a prefix.
fn loaded_module_path(module: HMODULE) -> Option<PathBuf> {
    let mut capacity = MAX_PATH as usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        // SAFETY: `module` is a live HMODULE supplied by the loader; `buffer` is writable for its
        // full length.
        let len = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
        if len == 0 {
            return None;
        }
        if len < buffer.len() {
            buffer.truncate(len);
            return Some(PathBuf::from(String::from_utf16_lossy(&buffer)));
        }
        // Truncated: Windows returns the buffer size (and sets ERROR_INSUFFICIENT_BUFFER on
        // current versions). Grow up to the documented maximum.
        if capacity >= 0x8000 {
            return None;
        }
        capacity *= 2;
    }
}

/// Lexical normalisation for the loader's path-identity check.
///
/// Windows paths are case-insensitive and accept `/` as a separator, and the loader sees two
/// spellings: the candidate it asked for and the module's recorded path. This makes them
/// comparable without touching the filesystem; the host-dependent part (8.3 aliases, symlinked
/// directories) is only used as a fallback in [`paths_equal`].
fn normalize_path_text(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('/', "\\");
    // Keep a drive root ("C:\") or a bare separator intact; strip a trailing separator from a
    // file path so "…\name.dll\" compares equal to "…\name.dll".
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.make_ascii_lowercase();
    text
}

/// Compare the loaded module path with the requested absolute path.
///
/// The primary contract is lexical and deterministic (case-insensitive, `/` == `\`, trailing
/// separators ignored). Only if that fails are both paths canonicalised once, which accepts the
/// same file reached through an 8.3 alias or a symlinked directory but still rejects a different
/// file; a canonicalisation failure keeps the refusal.
fn paths_equal(loaded: &Path, requested: &Path) -> bool {
    if normalize_path_text(loaded) == normalize_path_text(requested) {
        return true;
    }
    match (
        std::fs::canonicalize(loaded),
        std::fs::canonicalize(requested),
    ) {
        (Ok(loaded), Ok(requested)) => {
            normalize_path_text(&loaded) == normalize_path_text(&requested)
        }
        _ => false,
    }
}

/// Fail-closed path-identity check for one successfully loaded module.
///
/// The HMODULE leak is deliberate (see the module docs); when this returns `Err` the caller
/// returns immediately, so the rejected module is never used for an FFX call and is never freed.
fn confirm_loaded_path(
    spec: &'static DllSpec,
    handle: HMODULE,
    requested: &Path,
) -> Result<PathBuf, FfxError> {
    let Some(loaded) = loaded_module_path(handle) else {
        return Err(FfxError::LoadPathMismatch {
            dll: spec.file_names[0],
            reason: format!(
                "the loaded module path could not be read; refusing an unverified load of '{}'",
                requested.display()
            ),
        });
    };
    if paths_equal(&loaded, requested) {
        return Ok(loaded);
    }
    Err(FfxError::LoadPathMismatch {
        dll: spec.file_names[0],
        reason: format!(
            "the loaded module '{}' is not the requested absolute path '{}'; refusing a module \
             outside the product directory",
            loaded.display(),
            requested.display()
        ),
    })
}

fn resolve_export(module: HMODULE, name: &'static str) -> windows::Win32::Foundation::FARPROC {
    let name = std::ffi::CString::new(name).ok()?;
    // SAFETY: `module` is a live HMODULE; `name` is a null-terminated ASCII export name.
    unsafe {
        GetProcAddress(
            module,
            windows::core::PCSTR::from_raw(name.as_ptr() as *const u8),
        )
    }
}

/// `DX12_*_DLL_DIR` as a UTF-16 string. Returns `None` for unset, empty or unreadable names.
fn environment_value(name: &str) -> Option<String> {
    let name = wide(name);
    let mut buffer = vec![0u16; MAX_PATH as usize];
    loop {
        // SAFETY: both buffers are valid for the lengths passed.
        let len = unsafe {
            GetEnvironmentVariableW(PCWSTR::from_raw(name.as_ptr()), Some(buffer.as_mut_slice()))
        };
        if len == 0 {
            return None;
        }
        if (len as usize) < buffer.len() {
            buffer.truncate(len as usize);
            return Some(String::from_utf16_lossy(&buffer));
        }
        buffer.resize(len as usize + 1, 0);
    }
}

/// Directory of the module containing this code (`dx12_mc.dll`), or `None`.
///
/// The address of [`module_directory`] itself is the "module handle from address" input, exactly
/// like `fsr4_upscale.cpp:119-133`. `UNCHANGED_REFCOUNT` keeps this from pinning the module.
fn module_directory() -> Option<PathBuf> {
    let mut module = HMODULE::default();
    let address = module_directory as *const () as *const u16;
    // SAFETY: the address is inside this loaded image; `module` is a valid out pointer.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR::from_raw(address),
            &mut module,
        )
    }
    .ok()?;
    loaded_module_path(module).and_then(|path| path.parent().map(Path::to_path_buf))
}

fn copy_c_string(value: *const c_char) -> String {
    if value.is_null() {
        return "(null)".to_owned();
    }
    // SAFETY: FFX version names are null-terminated C strings owned by the provider.
    unsafe { CStr::from_ptr(value) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_map(pairs: &[(&'static str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<&'static str, String> = pairs
            .iter()
            .map(|(key, value)| (*key, (*value).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn the_search_order_is_env_then_module_dir_and_never_a_bare_name() {
        let env = env_map(&[("DX12_FSR4_DLL_DIR", "C:\\sdk\\bin\\")]);
        let module_dir = Path::new("C:\\game\\dx12mod");
        let list = candidates(&UPSCALER_DLL, &env, Some(module_dir));
        assert_eq!(
            list,
            vec![
                Candidate {
                    file_name: "amd_fidelityfx_upscaler_dx12.dll",
                    path: "C:\\sdk\\bin\\amd_fidelityfx_upscaler_dx12.dll".to_owned(),
                    kind: CandidateKind::Env("DX12_FSR4_DLL_DIR"),
                },
                Candidate {
                    file_name: "amd_fidelityfx_upscaler_dx12.dll",
                    path: "C:\\game\\dx12mod\\amd_fidelityfx_upscaler_dx12.dll".to_owned(),
                    kind: CandidateKind::ModuleDir,
                },
            ],
            "the product never falls back to a bare System32/PATH name"
        );
        for candidate in &list {
            assert!(
                Path::new(&candidate.path).is_absolute(),
                "every candidate is absolute: {}",
                candidate.path
            );
        }
        assert_eq!(
            candidates(&UPSCALER_DLL, &env_map(&[]), None),
            Vec::<Candidate>::new(),
            "with no env override and no module directory there is nothing to try; a bare name is \
             never a candidate"
        );
    }

    #[test]
    fn a_relative_environment_directory_is_not_a_candidate() {
        // A relative override would be resolved against the process CWD (the instance directory a
        // planted same-named DLL could win from), so it is ignored instead.
        let env = env_map(&[
            ("DX12_NRC_DLL_DIR", "relative\\bin"),
            ("DX12_FSR4_DLL_DIR", "C:\\sdk\\bin"),
        ]);
        let list = candidates(
            &RADIANCECACHE_DLL,
            &env,
            Some(Path::new("C:\\game\\dx12mod")),
        );
        assert_eq!(list.len(), 2, "only the absolute override + module dir");
        assert_eq!(list[0].kind, CandidateKind::Env("DX12_FSR4_DLL_DIR"));
        assert_eq!(list[1].kind, CandidateKind::ModuleDir);
        assert!(list.iter().all(|c| Path::new(&c.path).is_absolute()));
    }

    #[test]
    fn a_duplicate_env_and_module_directory_is_loaded_once() {
        let env = env_map(&[("DX12_FSR4_DLL_DIR", "C:\\game\\dx12mod")]);
        let list = candidates(&UPSCALER_DLL, &env, Some(Path::new("C:\\game\\dx12mod")));
        assert_eq!(list.len(), 1, "module dir == env dir must not appear twice");
        assert_eq!(list[0].kind, CandidateKind::Env("DX12_FSR4_DLL_DIR"));
    }

    #[test]
    fn the_env_sdk_name_is_tried_without_any_system32_fallback() {
        // Install QA finding F3: a bundle that carries only the canonical SDK name
        // (`amd_fidelityfx_loader_dx12.dll`) must be found. The old file-name-first loop tried the
        // bare first name on the system path before the explicit directory's second name, and the
        // old opt-in could still resurrect C:\Windows\System32\amd_fidelityfx_dx12.dll; neither
        // exists now.
        let bundle = env_map(&[("DX12_FSR4_DLL_DIR", "C:\\bundle\\signedbin")]);
        let list = candidates(&LOADER_DLL, &bundle, None);
        let names: Vec<_> = list.iter().map(|candidate| candidate.file_name).collect();
        assert_eq!(
            names,
            ["amd_fidelityfx_dx12.dll", "amd_fidelityfx_loader_dx12.dll"],
            "the env directory is tried for both accepted names and nothing else"
        );
        assert_eq!(
            list[1].path,
            "C:\\bundle\\signedbin\\amd_fidelityfx_loader_dx12.dll"
        );
        assert_eq!(list[1].kind, CandidateKind::Env("DX12_FSR4_DLL_DIR"));
        assert!(list.iter().all(|c| Path::new(&c.path).is_absolute()));
    }

    #[test]
    fn the_loader_tries_both_sdk_file_names_in_every_location() {
        let env = env_map(&[]);
        let module_dir = Path::new("C:\\game\\dx12mod");
        let list = candidates(&LOADER_DLL, &env, Some(module_dir));
        let names: Vec<_> = list.iter().map(|candidate| candidate.file_name).collect();
        assert_eq!(
            names,
            vec!["amd_fidelityfx_dx12.dll", "amd_fidelityfx_loader_dx12.dll"],
            "the alias order matches fsr4_upscale.cpp:298-299"
        );
        assert_eq!(list.len(), 2, "both names are tried beside dx12_mc.dll");
        assert!(list.iter().all(|c| c.kind == CandidateKind::ModuleDir));
    }

    #[test]
    fn the_framegen_search_order_prefers_its_own_env_then_the_fsr4_dir() {
        // `deploy-dx12-26.4.ps1` copies all five signed DLLs into one directory, so DX12_FG_DLL_DIR
        // is the dedicated override and DX12_FSR4_DLL_DIR the shared fallback (manifest §8).
        let env = env_map(&[
            ("DX12_FG_DLL_DIR", "C:\\fg\\"),
            ("DX12_FSR4_DLL_DIR", "C:\\fsr4"),
        ]);
        let list = candidates(&FRAMEGEN_DLL, &env, None);
        assert_eq!(
            list,
            vec![
                Candidate {
                    file_name: "amd_fidelityfx_framegeneration_dx12.dll",
                    path: "C:\\fg\\amd_fidelityfx_framegeneration_dx12.dll".to_owned(),
                    kind: CandidateKind::Env("DX12_FG_DLL_DIR"),
                },
                Candidate {
                    file_name: "amd_fidelityfx_framegeneration_dx12.dll",
                    path: "C:\\fsr4\\amd_fidelityfx_framegeneration_dx12.dll".to_owned(),
                    kind: CandidateKind::Env("DX12_FSR4_DLL_DIR"),
                },
            ]
        );
    }

    #[test]
    fn all_five_redstone_specs_are_data_driven_and_distinct() {
        let keys: Vec<_> = REDSTONE_DLLS.iter().map(|spec| spec.key).collect();
        assert_eq!(
            keys,
            vec![
                "loader",
                "upscaler",
                "framegen",
                "denoiser",
                "radiancecache"
            ]
        );
        let names: Vec<_> = REDSTONE_DLLS
            .iter()
            .map(|spec| spec.file_names[0])
            .collect();
        assert!(names.contains(&"amd_fidelityfx_upscaler_dx12.dll"));
        assert!(names.contains(&"amd_fidelityfx_framegeneration_dx12.dll"));
        assert!(names.contains(&"amd_fidelityfx_denoiser_dx12.dll"));
        assert!(names.contains(&"amd_fidelityfx_radiancecache_dx12.dll"));
        assert_eq!(LOADER_DLL.required_exports.len(), 4);
        assert!(LOADER_DLL.required_exports.contains(&"ffxCreateContext"));
    }

    #[test]
    fn provider_ids_and_version_lists_are_log_ready() {
        assert_eq!(provider_id_text(0x0100_1002), "0x0000000001001002");
        let versions = vec![
            VersionInfo {
                id: 0x0100_1002,
                name: "FSR Upscaling 4.1.2".to_owned(),
            },
            VersionInfo {
                id: 7,
                name: "FSR Upscaling 3.1.4".to_owned(),
            },
        ];
        assert_eq!(
            versions_text(&versions),
            "FSR Upscaling 4.1.2[id=0x0000000001001002], FSR Upscaling 3.1.4[id=0x0000000000000007]"
        );
        assert_eq!(versions_text(&[]), "");
    }

    /// A real, harmless system DLL used only as a **loadable fixture**. The loader tests below
    /// prove the path read-back and refusal mechanics; no AMD/FFX provider is needed or used.
    fn loadable_fixture() -> PathBuf {
        let root = std::env::var_os("SystemRoot").expect("SystemRoot must be set on Windows");
        let dll = PathBuf::from(root).join("System32").join("version.dll");
        assert!(
            dll.is_file(),
            "loader test fixture missing: {}",
            dll.display()
        );
        dll
    }

    fn unique_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("redstone-ffx-loader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the loader test directory");
        dir
    }

    static PATH_FIXTURE: DllSpec = DllSpec {
        key: "path-fixture",
        env_vars: &[],
        file_names: &["version.dll"],
        required_exports: &[],
    };

    #[test]
    fn path_comparison_is_case_and_separator_insensitive_and_rejects_siblings() {
        let requested = Path::new("C:\\game\\dx12mod\\amd_fidelityfx_upscaler_dx12.dll");
        assert!(paths_equal(
            Path::new("c:/GAME/dx12mod/AMD_FIDELITYFX_UPSCALER_DX12.DLL"),
            requested
        ));
        assert!(paths_equal(
            Path::new("C:\\game\\dx12mod\\amd_fidelityfx_upscaler_dx12.dll\\"),
            requested
        ));
        assert!(!paths_equal(
            Path::new("C:\\game\\dx12mod2\\amd_fidelityfx_upscaler_dx12.dll"),
            requested
        ));
        assert!(!paths_equal(
            Path::new("C:\\game\\dx12mod\\amd_fidelityfx_dx12.dll"),
            requested
        ));
        assert!(!paths_equal(
            Path::new("C:\\Windows\\System32\\amd_fidelityfx_upscaler_dx12.dll"),
            requested
        ));
        assert!(
            !paths_equal(Path::new("amd_fidelityfx_upscaler_dx12.dll"), requested),
            "a bare name can never equal a verified absolute path"
        );
    }

    #[test]
    fn a_loaded_module_path_is_read_back_and_compared_with_the_verified_path() {
        let fixture = loadable_fixture();
        let handle = load_library(&fixture.to_string_lossy())
            .expect("the fixture DLL must load through the hardened loader");
        let loaded = loaded_module_path(handle).expect("GetModuleFileNameW on a live HMODULE");
        assert!(
            paths_equal(&loaded, &fixture),
            "loaded '{}' must be the requested '{}'",
            loaded.display(),
            fixture.display()
        );
        confirm_loaded_path(&PATH_FIXTURE, handle, &fixture)
            .expect("the loaded module is the verified absolute path");

        // Same loaded module, different verified path: a mismatched module must be refused.
        let planted = unique_dir("path-verify").join("amd_fidelityfx_upscaler_dx12.dll");
        let error = confirm_loaded_path(&PATH_FIXTURE, handle, &planted)
            .expect_err("a module loaded from another directory must be refused");
        match error {
            FfxError::LoadPathMismatch { dll, reason } => {
                assert_eq!(dll, PATH_FIXTURE.file_names[0]);
                assert!(
                    reason.contains(&fixture.to_string_lossy().into_owned()),
                    "the refusal must name the loaded path: {reason}"
                );
                assert!(
                    reason.contains(&planted.to_string_lossy().into_owned()),
                    "the refusal must name the requested path: {reason}"
                );
            }
            other => panic!("expected FfxError::LoadPathMismatch, got {other:?}"),
        }
    }

    #[test]
    fn a_provider_planted_beside_the_product_directory_is_never_loaded() {
        let root = unique_dir("planted-provider");
        let product = root.join("dx12mod");
        let planted = root.join("minecraft-instance-cwd");
        std::fs::create_dir_all(&product).expect("create product dir");
        std::fs::create_dir_all(&planted).expect("create planted dir");

        // Both files are the *same loadable DLL* under the provider's file name: the planted copy
        // is a viable plant, not a corrupt file, so a bare-name/CWD fallback would map it happily.
        let fixture = loadable_fixture();
        let provider_name = UPSCALER_DLL.file_names[0];
        let real = product.join(provider_name);
        std::fs::copy(&fixture, &real).expect("stage the product copy");
        let poison = planted.join(provider_name);
        std::fs::copy(&fixture, &poison).expect("stage the planted copy");

        // The production search list when DX12_FSR4_DLL_DIR points at the product directory: the
        // env candidate, then the same directory again (deduplicated). The planted directory is
        // never in the list - there is no CWD/PATH/System32 candidate to plant into.
        let product_text = product.to_string_lossy().into_owned();
        let planted_text = planted.to_string_lossy().into_owned();
        let poison_text = poison.to_string_lossy().into_owned();
        let env_pairs = [("DX12_FSR4_DLL_DIR", product_text.as_str())];
        let env = env_map(&env_pairs);
        let list = candidates(&UPSCALER_DLL, &env, Some(&product));
        assert_eq!(list.len(), 1, "env dir == module dir is loaded once");
        assert_eq!(list[0].path, real.to_string_lossy());
        assert!(
            list.iter()
                .all(|c| Path::new(&c.path).starts_with(&product)),
            "every candidate is confined to the product directory: {list:?}"
        );
        assert!(
            !list
                .iter()
                .any(|c| c.path.eq_ignore_ascii_case(&poison_text)),
            "the planted path is never a candidate: {list:?}"
        );

        let module = Module::load_candidates(&UPSCALER_DLL, &list)
            .expect("the product copy must load through the hardened loader");
        assert_eq!(module.path, real.to_string_lossy(), "the product copy won");
        let loaded = loaded_module_path(module.handle).expect("read the loaded module path");
        assert!(
            paths_equal(&loaded, &real),
            "the module mapped is the product file: '{}'",
            loaded.display()
        );
        assert!(
            !paths_equal(&loaded, &poison),
            "the planted copy must not be the loaded module"
        );

        // The plant is loadable, and the path gate refuses it as the verified file.
        let planted_handle = load_library(&poison.to_string_lossy())
            .expect("the planted fixture must itself be a loadable DLL");
        let planted_loaded =
            loaded_module_path(planted_handle).expect("read the planted module path");
        assert!(paths_equal(&planted_loaded, &poison));
        let refusal = confirm_loaded_path(&UPSCALER_DLL, planted_handle, &real)
            .expect_err("a planted module must never be accepted as the verified file");
        assert!(
            matches!(refusal, FfxError::LoadPathMismatch { .. }),
            "{refusal:?}"
        );

        // No fallback: a missing product file is a typed DllNotFound that names only the absolute
        // candidate. (The mapped product copy is locked, so this uses a fresh file name.)
        static MISSING: DllSpec = DllSpec {
            key: "loader-qa-missing-provider",
            env_vars: &["DX12_FSR4_DLL_DIR"],
            file_names: &["redstone_ffx_absent_provider.dll"],
            required_exports: &[],
        };
        let env_pairs = [("DX12_FSR4_DLL_DIR", product_text.as_str())];
        let missing_env = env_map(&env_pairs);
        let missing_list = candidates(&MISSING, &missing_env, Some(&product));
        let error = match Module::load_candidates(&MISSING, &missing_list) {
            Ok(module) => panic!(
                "an absent product file must not fall back to the planted copy (loaded '{}')",
                module.path
            ),
            Err(error) => error,
        };
        match error {
            FfxError::DllNotFound { searched, .. } => {
                assert!(
                    searched.contains(&product_text),
                    "the searched list names the absolute candidate: {searched}"
                );
                assert!(
                    !searched.contains(&planted_text) && !searched.contains(&poison_text),
                    "the searched list never names the planted directory: {searched}"
                );
            }
            other => panic!("expected FfxError::DllNotFound, got {other:?}"),
        }

        // Both mapped fixture copies stay locked until the test process exits; best effort only.
        let _ = std::fs::remove_file(&poison);
        let _ = std::fs::remove_file(&real);
    }

    #[test]
    fn the_error_text_names_the_missing_dll_candidates_and_the_required_export() {
        let missing = FfxError::DllNotFound {
            dll: "amd_fidelityfx_dx12.dll",
            searched: "C:\\sdk\\amd_fidelityfx_dx12.dll [126], \
                       amd_fidelityfx_loader_dx12.dll [126]"
                .to_owned(),
            env_hint: "DX12_FSR4_DLL_DIR/DX12_NRC_DLL_DIR".to_owned(),
        };
        let text = missing.to_string();
        assert!(text.contains("amd_fidelityfx_dx12.dll not found"), "{text}");
        assert!(text.contains("C:\\sdk\\amd_fidelityfx_dx12.dll"), "{text}");
        assert!(
            text.contains("DX12_FSR4_DLL_DIR/DX12_NRC_DLL_DIR"),
            "{text}"
        );

        let export = FfxError::MissingExport {
            dll: "amd_fidelityfx_dx12.dll",
            export: "ffxCreateContext",
        };
        assert_eq!(
            export.to_string(),
            "amd_fidelityfx_dx12.dll is missing required export ffxCreateContext"
        );

        let provider = FfxError::ContextCreate {
            code: crate::api::FFX_API_RETURN_NO_PROVIDER,
            text: "no provider",
        };
        assert_eq!(
            provider.to_string(),
            "ffxCreateContext failed: no provider (4)"
        );

        let crash = FfxError::DispatchCrashed;
        assert!(crash.to_string().contains("native exception (SEH)"));

        let mismatch = FfxError::LoadPathMismatch {
            dll: "amd_fidelityfx_dx12.dll",
            reason: "the loaded module 'C:\\cwd\\amd_fidelityfx_dx12.dll' is not the requested \
                     absolute path 'C:\\game\\dx12mod\\amd_fidelityfx_dx12.dll'"
                .to_owned(),
        };
        let text = mismatch.to_string();
        assert!(
            text.starts_with("amd_fidelityfx_dx12.dll load refused:"),
            "{text}"
        );
        assert!(text.contains("C:\\cwd\\amd_fidelityfx_dx12.dll"), "{text}");
    }

    #[test]
    fn a_missing_library_is_a_clean_win32_error_not_a_panic() {
        let missing =
            std::env::temp_dir().join(format!("redstone-ffx-missing-{}.dll", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        assert!(
            load_library(&missing.to_string_lossy()).is_err(),
            "LoadLibraryExW on a missing absolute path must return Err"
        );
    }

    /// An existing, loadable DLL that is *not* the pinned AMD binary: `enforce` must refuse it
    /// before the Windows loader is entered, `warn` must load it with a recorded verdict, and
    /// `off` must be identical to the pre-pin behaviour.
    #[test]
    fn the_runtime_pin_enforces_warns_and_switches_off_before_the_loader() {
        let root = unique_dir("trust-gate");
        let fixture = loadable_fixture();

        // Distinct base names: the Windows loader deduplicates modules by base name.
        let enforce_path = root.join("redstone_trust_enforce_fixture.dll");
        std::fs::copy(&fixture, &enforce_path).expect("stage the enforce fixture");
        let enforce_candidate = Candidate {
            file_name: "amd_fidelityfx_upscaler_dx12.dll",
            path: enforce_path.to_string_lossy().into_owned(),
            kind: CandidateKind::ModuleDir,
        };

        // `enforce`: the existing fixture fails the pin (size/hash/version). The loader returns
        // the typed error and never maps the module.
        let error = Module::load_candidates_with_policy(
            &UPSCALER_DLL,
            std::slice::from_ref(&enforce_candidate),
            TrustPolicy::Enforce,
        )
        .err()
        .expect("enforce must refuse an existing unpinned candidate");
        match &error {
            FfxError::Trust { dll, reason } => {
                assert_eq!(*dll, "upscaler");
                assert!(
                    reason.contains("does not match the pinned AMD FidelityFX SDK 2.4.0 manifest"),
                    "{reason}"
                );
                assert!(reason.contains("sha256 mismatch"), "{reason}");
            }
            other => panic!("expected FfxError::Trust, got {other:?}"),
        }

        // `warn`: the same candidate is checked, recorded as failing, and still loaded.
        let warn_path = root.join("redstone_trust_warn_fixture.dll");
        std::fs::copy(&fixture, &warn_path).expect("stage the warn fixture");
        let warn_candidate = Candidate {
            path: warn_path.to_string_lossy().into_owned(),
            ..enforce_candidate.clone()
        };
        let warned = Module::load_candidates_with_policy(
            &UPSCALER_DLL,
            std::slice::from_ref(&warn_candidate),
            TrustPolicy::Warn,
        )
        .expect("warn must not fail closed");
        let check = warned
            .trust
            .as_ref()
            .expect("warn records the policy verdict");
        assert!(!check.ok(), "the fixture is not the pinned upscaler");
        assert_eq!(check.policy, TrustPolicy::Warn);
        assert!(check.fail_closed_error().is_none());

        // `off` (default): no check at all, no verdict recorded, the fixture loads as before.
        let off_path = root.join("redstone_trust_off_fixture.dll");
        std::fs::copy(&fixture, &off_path).expect("stage the off fixture");
        let off_candidate = Candidate {
            path: off_path.to_string_lossy().into_owned(),
            ..enforce_candidate
        };
        let loaded = Module::load_candidates_with_policy(
            &UPSCALER_DLL,
            std::slice::from_ref(&off_candidate),
            TrustPolicy::Off,
        )
        .expect("off must keep the hardened path-only load");
        assert!(loaded.trust.is_none());
        assert_eq!(loaded.path, off_candidate.path);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A candidate that does not exist still advances through the search list and ends in
    /// `DllNotFound` under `enforce`; the pin is a check on existing files, not a new error for
    /// an absent install.
    #[test]
    fn the_runtime_pin_keeps_a_missing_candidate_as_dll_not_found() {
        let root = unique_dir("trust-missing");
        let candidate = Candidate {
            file_name: "amd_fidelityfx_upscaler_dx12.dll",
            path: root
                .join("redstone_trust_absent_fixture.dll")
                .to_string_lossy()
                .into_owned(),
            kind: CandidateKind::ModuleDir,
        };
        let error = Module::load_candidates_with_policy(
            &UPSCALER_DLL,
            std::slice::from_ref(&candidate),
            TrustPolicy::Enforce,
        )
        .err()
        .expect("an absent candidate must not load");
        assert!(
            matches!(error, FfxError::DllNotFound { .. }),
            "expected DllNotFound, got {error:?}"
        );
        let _ = std::fs::remove_file(&candidate.path);
        let _ = std::fs::remove_dir_all(&root);
    }
}
