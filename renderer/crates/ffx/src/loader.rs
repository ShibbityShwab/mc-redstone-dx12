//! Data-driven loader for the five signed Redstone DLLs (`PORTING-MANIFEST-ffx.md` §8).
//!
//! Search order, per DLL, ordered by **location first** and file name second:
//!
//! 1. every environment directory (`DX12_FSR4_DLL_DIR`, `DX12_NRC_DLL_DIR`,
//!    `DX12_FG_DLL_DIR`) for *all* accepted file names;
//! 2. the directory containing `dx12_mc.dll` (the installed `dx12mod/`) for all file names;
//! 3. the bare file name on the system search path, **only** when `DX12_ALLOW_SYSTEM_FFX=1`.
//!
//! Ordering by location is what keeps `C:\Windows\System32\amd_fidelityfx_dx12.dll` - installed by
//! the AMD driver, a different version from the pinned SDK 2.4.0 bundle - from shadowing the
//! canonical `amd_fidelityfx_loader_dx12.dll` in an explicit/env/installed directory. The release
//! ships and verifies the five signed DLLs, so the bare-name fallback is disabled by default: a
//! silent driver copy is a version skew, not a fallback (install QA finding F3). A developer
//! machine that deliberately relies on the driver copy can set `DX12_ALLOW_SYSTEM_FFX=1`.
//!
//! Every candidate that has a directory is loaded by **absolute path** so a same-named DLL on
//! `PATH` cannot win. The loader also pre-loads the provider module from the same directory
//! before the loader DLL is asked for a context; the FFX loader resolves providers from
//! already-loaded modules first, which pins the provider to the signed binary we verified.
//!
//! HMODULEs are deliberately leaked (never `FreeLibrary`): the AMD backends keep worker threads
//! and unloading them during shutdown has crashed the host (`fsr4_upscale.cpp:1276-1277`).

#![allow(unsafe_code)] // LoadLibraryW / GetProcAddress are process-wide Win32 calls.

use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};
use std::ptr;

use redstone_diag::evidence;
use windows::Win32::Foundation::{HMODULE, MAX_PATH};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::System::Environment::GetEnvironmentVariableW;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LoadLibraryW,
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
    SystemPath,
}

/// Opt-in for the legacy bare-file-name fallback (`LoadLibraryW("amd_fidelityfx_dx12.dll")`).
///
/// Without it the product never loads a provider out of `System32`/`PATH`: the release installs
/// and hash-verifies the five signed DLLs, so the only accepted locations are the environment
/// directories and the directory of `dx12_mc.dll`.
pub const ALLOW_SYSTEM_FFX_ENV: &str = "DX12_ALLOW_SYSTEM_FFX";

/// `true` when the process explicitly opted in to the system-search-path fallback.
///
/// Accepts `1`, `true`, `yes` and `on` (case-insensitive); anything else keeps the fallback off.
pub fn allow_system_path() -> bool {
    parse_opt_in(environment_value(ALLOW_SYSTEM_FFX_ENV).as_deref())
}

/// Pure parser behind [`allow_system_path`], so the accepted spellings are unit-testable without
/// mutating the process environment.
fn parse_opt_in(value: Option<&str>) -> bool {
    let Some(value) = value else { return false };
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// One `LoadLibraryW` attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub file_name: &'static str,
    pub path: String,
    pub kind: CandidateKind,
    pub absolute: bool,
}

/// Build the search list for `spec` without touching the filesystem.
///
/// Candidates are ordered by **location** first (environment directories, then the module
/// directory, then - opt-in only - the bare system-path names), and by file name second. The
/// previous file-name-first order let the bare `amd_fidelityfx_dx12.dll` on `System32` win over
/// `$DX12_FSR4_DLL_DIR\amd_fidelityfx_loader_dx12.dll` (install QA finding F3).
///
/// `env` is injected so the ordering is unit-testable; production passes
/// [`environment_value`]. `allow_system_path` is [`allow_system_path`] in production and an
/// explicit argument in tests. Duplicate paths are removed.
pub fn candidates(
    spec: &DllSpec,
    env: &dyn Fn(&str) -> Option<String>,
    module_dir: Option<&Path>,
    allow_system_path: bool,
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
        if dir.is_empty() {
            continue;
        }
        for file_name in spec.file_names {
            push(Candidate {
                file_name,
                path: format!("{dir}\\{file_name}"),
                kind: CandidateKind::Env(var),
                absolute: true,
            });
        }
    }

    if let Some(dir) = module_dir {
        for file_name in spec.file_names {
            push(Candidate {
                file_name,
                path: dir.join(file_name).to_string_lossy().into_owned(),
                kind: CandidateKind::ModuleDir,
                absolute: true,
            });
        }
    }

    if allow_system_path {
        for file_name in spec.file_names {
            push(Candidate {
                file_name,
                path: (*file_name).to_owned(),
                kind: CandidateKind::SystemPath,
                absolute: false,
            });
        }
    }
    out
}

/// One-line explanation appended to the typed error when the system-path fallback is off, so the
/// log line names both the missing file and the switch that would restore the old behaviour.
fn system_path_note(allow_system_path: bool) -> String {
    if allow_system_path {
        String::new()
    } else {
        format!("system search path (skipped: {ALLOW_SYSTEM_FFX_ENV}=1 allows a driver copy)")
    }
}

/// Check whether one candidate list contains a bare (system-search-path) file name.
#[cfg(test)]
fn has_system_path_candidate(list: &[Candidate]) -> bool {
    list.iter()
        .any(|candidate| candidate.kind == CandidateKind::SystemPath)
}

/// A loaded module. The HMODULE is never freed (see module docs).
pub struct Module {
    pub spec_key: &'static str,
    pub file_name: &'static str,
    pub path: String,
    handle: HMODULE,
}

impl Module {
    /// Resolve and load one DLL through the fixed search order.
    pub fn load(spec: &'static DllSpec) -> Result<Self, FfxError> {
        let module_dir = module_directory();
        let allow_system = allow_system_path();
        let candidates = candidates(
            spec,
            &environment_value,
            module_dir.as_deref(),
            allow_system,
        );
        let mut searched = Vec::new();
        for candidate in &candidates {
            match load_library(&candidate.path) {
                Ok(handle) => {
                    let via = match candidate.kind {
                        CandidateKind::SystemPath => "from the system search path".to_owned(),
                        CandidateKind::Env(var) => format!("via {var}"),
                        CandidateKind::ModuleDir => "beside dx12_mc.dll".to_owned(),
                    };
                    evidence(format!("[dx12-fsr] loaded {} ({via})", candidate.path));
                    return Ok(Self {
                        spec_key: spec.key,
                        file_name: candidate.file_name,
                        path: candidate.path.clone(),
                        handle,
                    });
                }
                Err(error) => searched.push(format!("{} [{error}]", candidate.path)),
            }
        }
        let note = system_path_note(allow_system);
        if !note.is_empty() {
            searched.push(note);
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
            Err(error) => {
                evidence(format!(
                    "[dx12-ffx] {} module not preloaded: {error}; ffxCreateContext will search \
                     the loader's own directory",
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

        let mut raw: FfxContext = ptr::null_mut();
        let code =
            unsafe { (self.create_context)(&mut raw, &mut descs.upscale.header, ptr::null()) };
        if code != FFX_API_RETURN_OK || raw.is_null() {
            return Err(FfxError::ContextCreate {
                code,
                text: api::return_code_text(code),
            });
        }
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

fn load_library(path: &str) -> Result<HMODULE, u32> {
    let name = wide(path);
    // SAFETY: `name` is a null-terminated UTF-16 buffer that outlives the call.
    match unsafe { LoadLibraryW(PCWSTR::from_raw(name.as_ptr())) } {
        Ok(handle) => Ok(handle),
        // SAFETY: GetLastError has no preconditions; it reads the calling thread's last error.
        Err(_) => Err(unsafe { windows::Win32::Foundation::GetLastError().0 }),
    }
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
    let mut buffer = vec![0u16; MAX_PATH as usize];
    // SAFETY: `module` is live; the buffer is valid for its length.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    let path = PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
    path.parent().map(Path::to_path_buf)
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
    fn the_search_order_is_env_then_module_dir_and_no_system_path_by_default() {
        let env = env_map(&[("DX12_FSR4_DLL_DIR", "C:\\sdk\\bin\\")]);
        let module_dir = Path::new("C:\\game\\dx12mod");
        let list = candidates(&UPSCALER_DLL, &env, Some(module_dir), false);
        assert_eq!(
            list,
            vec![
                Candidate {
                    file_name: "amd_fidelityfx_upscaler_dx12.dll",
                    path: "C:\\sdk\\bin\\amd_fidelityfx_upscaler_dx12.dll".to_owned(),
                    kind: CandidateKind::Env("DX12_FSR4_DLL_DIR"),
                    absolute: true,
                },
                Candidate {
                    file_name: "amd_fidelityfx_upscaler_dx12.dll",
                    path: "C:\\game\\dx12mod\\amd_fidelityfx_upscaler_dx12.dll".to_owned(),
                    kind: CandidateKind::ModuleDir,
                    absolute: true,
                },
            ],
            "the product never falls back to a bare System32/PATH name"
        );
        assert!(!has_system_path_candidate(&list));
    }

    #[test]
    fn the_system_path_fallback_is_explicit_opt_in() {
        for value in [None, Some(""), Some("0"), Some("false"), Some("nope")] {
            assert!(
                !parse_opt_in(value),
                "DX12_ALLOW_SYSTEM_FFX={value:?} must keep the fallback off"
            );
        }
        for value in [
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some(" yes "),
            Some("On"),
        ] {
            assert!(
                parse_opt_in(value),
                "DX12_ALLOW_SYSTEM_FFX={value:?} must enable the fallback"
            );
        }

        let env = env_map(&[]);
        let list = candidates(&UPSCALER_DLL, &env, None, true);
        assert_eq!(
            list,
            vec![Candidate {
                file_name: "amd_fidelityfx_upscaler_dx12.dll",
                path: "amd_fidelityfx_upscaler_dx12.dll".to_owned(),
                kind: CandidateKind::SystemPath,
                absolute: false,
            }]
        );
    }

    #[test]
    fn a_duplicate_env_and_module_directory_is_loaded_once() {
        let env = env_map(&[("DX12_FSR4_DLL_DIR", "C:\\game\\dx12mod")]);
        let list = candidates(
            &UPSCALER_DLL,
            &env,
            Some(Path::new("C:\\game\\dx12mod")),
            false,
        );
        assert_eq!(list.len(), 1, "module dir == env dir must not appear twice");
        assert_eq!(list[0].kind, CandidateKind::Env("DX12_FSR4_DLL_DIR"));
    }

    #[test]
    fn an_env_sdk_name_beats_the_bare_system32_loader_name() {
        // Install QA finding F3: a bundle that carries only the canonical SDK name
        // (`amd_fidelityfx_loader_dx12.dll`) must win over C:\Windows\System32\amd_fidelityfx_dx12.dll.
        // The old file-name-first loop tried the bare first name on the system path before the
        // explicit directory's second name.
        let bundle = env_map(&[("DX12_FSR4_DLL_DIR", "C:\\bundle\\signedbin")]);
        let list = candidates(&LOADER_DLL, &bundle, None, true);
        let names: Vec<_> = list.iter().map(|candidate| candidate.file_name).collect();
        assert_eq!(
            names,
            vec![
                "amd_fidelityfx_dx12.dll",
                "amd_fidelityfx_loader_dx12.dll",
                "amd_fidelityfx_dx12.dll",
                "amd_fidelityfx_loader_dx12.dll",
            ],
            "env directory first for both names, then the opt-in bare names"
        );
        assert_eq!(
            list[1].path,
            "C:\\bundle\\signedbin\\amd_fidelityfx_loader_dx12.dll"
        );
        assert_eq!(list[1].kind, CandidateKind::Env("DX12_FSR4_DLL_DIR"));
        assert_eq!(list[2].kind, CandidateKind::SystemPath);
        assert_eq!(list[2].path, "amd_fidelityfx_dx12.dll");

        // Without the opt-in, the explicit SDK name is the only loader candidate.
        let strict = candidates(&LOADER_DLL, &bundle, None, false);
        assert_eq!(strict.len(), 2);
        assert_eq!(strict[1].file_name, "amd_fidelityfx_loader_dx12.dll");
        assert!(strict.iter().all(|c| c.absolute));
    }

    #[test]
    fn the_loader_tries_both_sdk_file_names_in_every_location() {
        let env = env_map(&[]);
        let module_dir = Path::new("C:\\game\\dx12mod");
        let list = candidates(&LOADER_DLL, &env, Some(module_dir), false);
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
        let list = candidates(&FRAMEGEN_DLL, &env, None, false);
        assert_eq!(
            list,
            vec![
                Candidate {
                    file_name: "amd_fidelityfx_framegeneration_dx12.dll",
                    path: "C:\\fg\\amd_fidelityfx_framegeneration_dx12.dll".to_owned(),
                    kind: CandidateKind::Env("DX12_FG_DLL_DIR"),
                    absolute: true,
                },
                Candidate {
                    file_name: "amd_fidelityfx_framegeneration_dx12.dll",
                    path: "C:\\fsr4\\amd_fidelityfx_framegeneration_dx12.dll".to_owned(),
                    kind: CandidateKind::Env("DX12_FSR4_DLL_DIR"),
                    absolute: true,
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
    }

    #[test]
    fn a_missing_library_is_a_clean_win32_error_not_a_panic() {
        let missing =
            std::env::temp_dir().join(format!("redstone-ffx-missing-{}.dll", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        assert!(
            load_library(&missing.to_string_lossy()).is_err(),
            "LoadLibraryW on a missing path must return Err"
        );
    }
}
