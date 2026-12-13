//! Runtime DXC discovery and `lib_6_3` compilation for the W4 DXR path.
//!
//! # Why a runtime load and not a link-time import
//!
//! `dxcompiler.dll` is an optional tool: the shipped `dx12_mc.dll` must load on a machine without
//! it and the DXR path must then fail with a *clear* reason instead of disabling itself silently
//! (`PORTING-MANIFEST-rt.md` §10.1). The `windows` crate already declares the DXC COM interfaces
//! and `DxcCreateInstance`, but the latter is a `link!("dxcompiler.dll")` import: calling it would
//! add a load-time dependency on the DLL. This module therefore resolves
//! `LoadLibraryW`/`GetProcAddress("DxcCreateInstance")` itself and **never references** the linked
//! function; the COM interfaces are used only through their vtables, which is exactly what the
//! oracle's `LoadLibraryExW` + `GetProcAddress` did (`native/src/dx12_rt_scene.cpp:334-506`).
//!
//! # Search order
//!
//! The frozen oracle tried `<dll dir>`, the system path, the highest Windows Kits
//! `bin\<ver>\x64` and `<workspace>\tools\dxc\bin\x64`. The Rust path keeps that order but lets an
//! explicit override win, which is the only reliable way to pin a compiler on a machine with both
//! a SDK copy and a workspace copy:
//!
//! 1. `DX12_DXC_DIR` — a directory containing `dxcompiler.dll`, or the DLL path itself,
//! 2. the directory of this DLL (`dx12_mc.dll` / the test binary),
//! 3. the system search path (`LoadLibraryW("dxcompiler.dll")`),
//! 4. `%ProgramFiles(x86)%\Windows Kits\10\bin\<highest>\x64\dxcompiler.dll` (then
//!    `%ProgramFiles%`),
//! 5. `<workspace>\tools\dxc\bin\x64\dxcompiler.dll` (`redstone_diag::artifact_path`).
//!
//! # Failure contract
//!
//! A missing DLL returns [`DxcError::NotFound`] whose message lists **every** candidate it tried
//! and the `DX12_DXC_DIR` hint. There is no embedded-DXIL fallback in the Rust path: the oracle's
//! mask fallback existed to keep a shipped feature alive, while the smoke test's job is to prove
//! the authored path runs. `renderer/docs/RT.md` §5 records that decision.

#![allow(unsafe_code)] // LoadLibraryExW/GetProcAddress and the DXC COM vtables.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{FARPROC, HMODULE};
use windows::Win32::Graphics::Direct3D::Dxc::{
    CLSID_DxcCompiler, CLSID_DxcUtils, DXC_CP_UTF8, DXC_OUT_ERRORS, DXC_OUT_OBJECT, DxcBuffer,
    IDxcBlob, IDxcCompiler3, IDxcIncludeHandler, IDxcResult, IDxcUtils, IDxcVersionInfo,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH,
    LoadLibraryExW, LoadLibraryW,
};
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR};

/// Environment variable that pins the compiler directory (or the DLL path).
pub const DXC_DIR_ENV: &str = "DX12_DXC_DIR";

/// The DLL every load step looks for.
pub const DXC_DLL: &str = "dxcompiler.dll";

/// The export resolved out of `dxcompiler.dll`.
pub const DXC_ENTRY: &str = "DxcCreateInstance";

/// [`DXC_ENTRY`] as the NUL-terminated ANSI name `GetProcAddress` expects.
const DXC_ENTRY_C: &[u8] = b"DxcCreateInstance\0";

/// `DxcCreateInstance(rclsid, riid, ppv)` as the DLL exports it.
type CreateInstanceFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// Where a resolved `dxcompiler.dll` came from (evidence only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DxcOrigin {
    /// `DX12_DXC_DIR` override.
    Override,
    /// The directory of the loading module.
    ModuleDirectory,
    /// The loader's system search path.
    SystemSearch,
    /// A Windows Kits `bin\<version>\x64` directory.
    WindowsKits,
    /// `<workspace>\tools\dxc\bin\x64` (the oracle's workspace package).
    WorkspaceTools,
}

impl DxcOrigin {
    /// Lower-case evidence name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Override => DXC_DIR_ENV,
            Self::ModuleDirectory => "module-dir",
            Self::SystemSearch => "system-search",
            Self::WindowsKits => "windows-kits",
            Self::WorkspaceTools => "workspace-tools",
        }
    }
}

/// A resolved DXC installation.
#[derive(Debug, Clone)]
pub struct DxcLocation {
    dll: PathBuf,
    version: Option<(u32, u32)>,
    origin: DxcOrigin,
}

impl DxcLocation {
    /// The `dxcompiler.dll` path that was loaded.
    pub fn path(&self) -> &Path {
        &self.dll
    }

    /// The compiler's major/minor version, when `IDxcVersionInfo` answered.
    pub const fn version(&self) -> Option<(u32, u32)> {
        self.version
    }

    /// `"<major>.<minor>"` or `"unknown"`.
    pub fn version_text(&self) -> String {
        match self.version {
            Some((major, minor)) => format!("{major}.{minor}"),
            None => "unknown".to_owned(),
        }
    }

    /// How the DLL was found.
    pub const fn origin(&self) -> DxcOrigin {
        self.origin
    }

    /// The path as evidence text.
    pub fn display(&self) -> String {
        self.dll.display().to_string()
    }
}

/// A DXC failure. Every message is complete enough to paste into a report.
#[derive(Debug, thiserror::Error)]
pub enum DxcError {
    /// No `dxcompiler.dll` could be located or loaded.
    #[error(
        "dxcompiler.dll not found: no candidate could be loaded. Searched: {}. Set {DXC_DIR_ENV} \
         to the directory that contains dxcompiler.dll (or to the DLL itself).",
        searched.join("; ")
    )]
    NotFound {
        /// Every path/source that was tried, in order.
        searched: Vec<String>,
    },

    /// The DLL exists but `LoadLibraryExW` failed.
    #[error("loading {path} failed: {detail}")]
    LoadFailed {
        /// The DLL path.
        path: String,
        /// The loader error text (HRESULT and message).
        detail: String,
    },

    /// The DLL loaded but does not export `DxcCreateInstance`.
    #[error("{path} does not export {DXC_ENTRY}")]
    MissingEntry {
        /// The DLL path.
        path: String,
    },

    /// `DxcCreateInstance` failed for one of the DXC classes.
    #[error("DxcCreateInstance({what}) failed: HRESULT 0x{hr:08X}")]
    CreateInstance {
        /// The class that was requested (`IDxcUtils`, `IDxcCompiler3`, …).
        what: &'static str,
        /// The failing HRESULT.
        hr: u32,
    },

    /// The compiler rejected the source.
    #[error("DXC compile failed (HRESULT 0x{hr:08X}): {text}")]
    CompileFailed {
        /// The compile status HRESULT.
        hr: u32,
        /// DXC's error text (truncated to 900 characters like the oracle).
        text: String,
    },

    /// The compile succeeded but produced no object blob.
    #[error("DXC produced no object output (HRESULT 0x{hr:08X})")]
    OutputMissing {
        /// The HRESULT of `GetOutput(DXC_OUT_OBJECT)`.
        hr: u32,
    },

    /// The object is not a DXIL container.
    #[error(
        "DXC output is not a DXIL container (magic {:02X}{:02X}{:02X}{:02X}, expected \"DXBC\")",
        magic[0], magic[1], magic[2], magic[3]
    )]
    NotDxilContainer {
        /// The four bytes that were checked.
        magic: [u8; 4],
    },
}

/// A compiled `lib_6_3` library.
#[derive(Debug, Clone)]
pub struct CompiledLibrary {
    /// The DXIL container bytes (`DXBC` magic).
    pub dxil: Vec<u8>,
}

/// One loaded `dxcompiler.dll` plus its `DxcCreateInstance` export.
///
/// The module handle is intentionally **never** freed: every `IDxcCompiler3`/`IDxcBlob` the
/// runtime hands out lives in that module's address space, and a process-wide DXC load is the
/// oracle's behaviour (it caches `gDxcCreateInstance` and never calls `FreeLibrary` on success).
#[derive(Debug)]
pub struct DxcRuntime {
    location: DxcLocation,
    create: CreateInstanceFn,
    /// Kept for evidence and to document that the module stays loaded.
    _module: HMODULE,
}

impl DxcRuntime {
    /// Locate and load DXC, trying the documented search order.
    pub fn discover() -> Result<Self, DxcError> {
        let mut searched = Vec::new();
        for candidate in absolute_candidates() {
            searched.push(format!(
                "{} [{}]",
                candidate.path.display(),
                candidate.origin.name()
            ));
            if !candidate.path.is_file() {
                continue;
            }
            match load_module(&candidate.path) {
                Ok((module, create)) => {
                    let version = query_version(create);
                    return Ok(Self {
                        location: DxcLocation {
                            dll: candidate.path,
                            version,
                            origin: candidate.origin,
                        },
                        create,
                        _module: module,
                    });
                }
                Err(error) => searched.push(format!("load failed: {error}")),
            }
        }

        // The loader's own search path cannot be expressed as a file path; it is the oracle's
        // step 2 and the only step that honours a `dxcompiler.dll` placed beside `javaw.exe`.
        searched.push(format!("{DXC_DLL} [system-search]"));
        match load_system() {
            Ok((module, create, path)) => {
                let version = query_version(create);
                return Ok(Self {
                    location: DxcLocation {
                        dll: path,
                        version,
                        origin: DxcOrigin::SystemSearch,
                    },
                    create,
                    _module: module,
                });
            }
            Err(detail) => searched.push(format!("system load failed: {detail}")),
        }

        Err(DxcError::NotFound { searched })
    }

    /// The resolved installation.
    pub fn location(&self) -> &DxcLocation {
        &self.location
    }

    /// `"dxc <major>.<minor>"` or `"dxc unknown"` for evidence lines.
    pub fn version_text(&self) -> String {
        self.location.version_text()
    }

    /// Compile `source` for `target` (the smoke passes [`super::TARGET_PROFILE`]).
    pub fn compile(&self, source: &str, target: &str) -> Result<CompiledLibrary, DxcError> {
        self.compile_with_defines(source, target, &[])
    }

    /// Compile `source` for `target` with extra preprocessor arguments.
    ///
    /// The authored sun-cone library's sample count and cone angle are compile-time defines
    /// (`RT_SUN_CONE_SAMPLES`, `RT_SUN_ANGLE_DEG`, the pattern macro); the runtime fallback path
    /// must pass the same set the build-time artifact was compiled with so the two agree.
    pub fn compile_with_defines(
        &self,
        source: &str,
        target: &str,
        defines: &[String],
    ) -> Result<CompiledLibrary, DxcError> {
        self.compile_with_defines_entry(source, target, defines, None)
    }

    /// Compile `source` for `target`, optionally selecting one `-E` entry point.
    ///
    /// The W4.7/W4.8 compute artifacts are compiled with `-T cs_6_0 -E CSMain`; the runtime
    /// fallback must pass the same entry or DXC rejects the source (a compute target has no
    /// default entry). RT libraries keep `entry = None`.
    pub fn compile_with_defines_entry(
        &self,
        source: &str,
        target: &str,
        defines: &[String],
        entry: Option<&str>,
    ) -> Result<CompiledLibrary, DxcError> {
        let utils: IDxcUtils = self.create_instance(CLSID_DxcUtils, "IDxcUtils")?;
        let compiler: IDxcCompiler3 = self.create_instance(CLSID_DxcCompiler, "IDxcCompiler3")?;
        // `IDxcUtils` is not needed for an include-free in-memory compile, but creating it proves
        // the runtime is the real DXC and not a stub DLL that only exports the function.
        let _ = &utils;

        let mut arguments: Vec<&str> = compile_arguments(target).to_vec();
        if let Some(entry) = entry {
            arguments.push("-E");
            arguments.push(entry);
        }
        arguments.extend(defines.iter().map(String::as_str));
        let wide: Vec<Vec<u16>> = arguments.iter().map(|argument| wide(argument)).collect();
        let pcwstrs: Vec<PCWSTR> = wide.iter().map(|text| PCWSTR(text.as_ptr())).collect();
        let buffer = DxcBuffer {
            Ptr: source.as_ptr().cast(),
            Size: source.len(),
            Encoding: DXC_CP_UTF8.0,
        };

        // SAFETY: `buffer` describes `source` (alive for the call), `pcwstrs` are NUL-terminated
        // UTF-16 strings that outlive the call, and `None::<&IDxcIncludeHandler>` is the
        // documented "no include handler" argument.
        let result: IDxcResult =
            unsafe { compiler.Compile(&buffer, Some(&pcwstrs), None::<&IDxcIncludeHandler>) }
                .map_err(|error| DxcError::CompileFailed {
                    hr: error.code().0 as u32,
                    text: String::new(),
                })?;

        // SAFETY: `result` is the live compile result; `GetStatus` takes no pointers.
        let status = unsafe { result.GetStatus() }.unwrap_or(HRESULT(0));
        let mut errors: Option<IDxcBlob> = None;
        // SAFETY: the result object is live; `null_mut()` is the optional output-name pointer and
        // `errors` is a valid out-slot.
        let _ = unsafe { result.GetOutput(DXC_OUT_ERRORS, std::ptr::null_mut(), &mut errors) };
        let text = errors.as_ref().map(blob_text).unwrap_or_default();
        if status.0 < 0 {
            return Err(DxcError::CompileFailed {
                hr: status.0 as u32,
                text: truncate(text, 900),
            });
        }

        let mut object: Option<IDxcBlob> = None;
        let hr = unsafe { result.GetOutput(DXC_OUT_OBJECT, std::ptr::null_mut(), &mut object) };
        if let Err(error) = hr {
            return Err(DxcError::OutputMissing {
                hr: error.code().0 as u32,
            });
        }
        let Some(object) = object else {
            return Err(DxcError::OutputMissing { hr: 0 });
        };
        // SAFETY: the blob is live for the duration of this scope; its pointer/size describe its
        // own allocation, and a zero-length blob is handled without building a slice from null.
        // SAFETY: the blob is live and `GetBufferSize` takes no pointers.
        let size = unsafe { object.GetBufferSize() };
        let bytes: &[u8] = if size == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(object.GetBufferPointer().cast::<u8>(), size) }
        };
        let mut magic = [0u8; 4];
        if bytes.len() >= 4 {
            magic.copy_from_slice(&bytes[..4]);
        }
        if !is_dxil_container(bytes) {
            return Err(DxcError::NotDxilContainer { magic });
        }
        Ok(CompiledLibrary {
            dxil: bytes.to_vec(),
        })
    }

    fn create_instance<T: Interface>(
        &self,
        class: GUID,
        what: &'static str,
    ) -> Result<T, DxcError> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: `self.create` is `dxcompiler.dll!DxcCreateInstance` (validated by the module
        // load); both GUID pointers and the out-slot are valid for the call.
        let hr = unsafe { (self.create)(&class, &T::IID, &mut raw) };
        if hr.0 < 0 || raw.is_null() {
            return Err(DxcError::CreateInstance {
                what,
                hr: hr.0 as u32,
            });
        }
        // SAFETY: `raw` is a newly created COM interface of exactly the requested class, and
        // `from_raw` takes ownership of the reference `DxcCreateInstance` returned.
        Ok(unsafe { T::from_raw(raw) })
    }
}

/// The compile arguments, in order (`RT.md` §5): DXC's shader library profile first.
pub fn compile_arguments(target: &str) -> [&str; 5] {
    // `-HV 2018` keeps the resource-binding rules the oracle compiles with
    // (`dx12_rt_scene.cpp:558-565`); `-O3` is the shipped optimisation level.
    ["-T", target, "-O3", "-HV", "2018"]
}

/// Whether `bytes` is a DXIL container (the oracle's `DXBC` magic check).
pub fn is_dxil_container(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && &bytes[..4] == b"DXBC"
}

/// One absolute candidate for [`DxcRuntime::discover`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    path: PathBuf,
    origin: DxcOrigin,
}

/// Build the absolute-path candidates in search order.
fn absolute_candidates() -> Vec<Candidate> {
    let mut candidates = Vec::new();
    if let Some(path) = override_candidate() {
        candidates.push(path);
    }
    if let Some(dir) = module_directory() {
        candidates.push(Candidate {
            path: dir.join(DXC_DLL),
            origin: DxcOrigin::ModuleDirectory,
        });
    }
    for path in windows_kits_candidates() {
        candidates.push(Candidate {
            path,
            origin: DxcOrigin::WindowsKits,
        });
    }
    candidates.push(Candidate {
        path: redstone_diag::artifact_path("tools/dxc/bin/x64/dxcompiler.dll"),
        origin: DxcOrigin::WorkspaceTools,
    });
    candidates
}

/// The `DX12_DXC_DIR` candidate: a directory, or the DLL path itself.
fn override_candidate() -> Option<Candidate> {
    let value = std::env::var_os(DXC_DIR_ENV)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    let path = if path.file_name().is_some_and(|name| name == DXC_DLL) {
        path
    } else {
        path.join(DXC_DLL)
    };
    Some(Candidate {
        path,
        origin: DxcOrigin::Override,
    })
}

/// Every Windows Kits `bin\<version>\x64\dxcompiler.dll`, highest version first.
fn windows_kits_candidates() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in programs_roots() {
        if root.as_os_str().is_empty() {
            continue;
        }
        let bin = root.join("Windows Kits").join("10").join("bin");
        let Ok(entries) = std::fs::read_dir(&bin) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        // `10.0.<build>.0` sorts lexicographically in numeric order, exactly like the oracle's
        // `FindFirstFileW` comparison.
        versions.sort();
        versions.reverse();
        for version in versions {
            let candidate = version.join("x64").join(DXC_DLL);
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    found
}

/// `%ProgramFiles(x86)%` then `%ProgramFiles%` (the oracle's order).
fn programs_roots() -> [PathBuf; 2] {
    [
        std::env::var_os("ProgramFiles(x86)")
            .map(PathBuf::from)
            .unwrap_or_default(),
        std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_default(),
    ]
}

/// The directory this module's DLL lives in.
///
/// Under Minecraft the module is `dx12_mc.dll`; in the GPU probe it is the test executable. The
/// address of a private static resolves the *loading* module (`GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS`),
/// which is the same trick `native/src/dx12_diag_log.cpp:40-55` uses.
fn module_directory() -> Option<PathBuf> {
    static MODULE_MARKER: u8 = 0;
    let mut module = HMODULE::default();
    let address = &MODULE_MARKER as *const u8 as *const u16;
    // SAFETY: `address` points into this module, the flags request no reference-count change, and
    // `module` is a valid out-slot.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address),
            &mut module,
        )
    }
    .ok()?;
    let mut buffer = [0u16; 260];
    // SAFETY: `module` came from the successful lookup above and `buffer` is a writable
    // MAX_PATH-sized UTF-16 array.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    let path = PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
    path.parent().map(Path::to_path_buf)
}

/// Load `path` with the altered search path so `dxil.dll` beside it is found.
fn load_module(path: &Path) -> Result<(HMODULE, CreateInstanceFn), DxcError> {
    let wide = wide(&path.display().to_string());
    // SAFETY: `wide` is NUL-terminated and outlives the call; `LOAD_WITH_ALTERED_SEARCH_PATH`
    // makes the DLL's own directory the first search location (its `dxil.dll` dependency).
    let module =
        unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH) }
            .map_err(|error| DxcError::LoadFailed {
                path: path.display().to_string(),
                detail: error.to_string(),
            })?;
    resolve_entry(module, path)
}

/// The loader's system search path (`LoadLibraryW("dxcompiler.dll")`).
fn load_system() -> Result<(HMODULE, CreateInstanceFn, PathBuf), String> {
    let name = wide(DXC_DLL);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let module =
        unsafe { LoadLibraryW(PCWSTR(name.as_ptr())) }.map_err(|error| error.to_string())?;
    let (module, create) = resolve_entry(module, Path::new(DXC_DLL)).map_err(|error| {
        // A module loaded from the system path must be resolved before falling through, so its
        // path is reported through the error.
        error.to_string()
    })?;
    let mut buffer = [0u16; 260];
    // SAFETY: `module` is a live HMODULE owned by this process.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
    let path = if len == 0 || len >= buffer.len() {
        PathBuf::from(DXC_DLL)
    } else {
        PathBuf::from(String::from_utf16_lossy(&buffer[..len]))
    };
    Ok((module, create, path))
}

/// Resolve `DxcCreateInstance` out of a loaded module.
fn resolve_entry(module: HMODULE, path: &Path) -> Result<(HMODULE, CreateInstanceFn), DxcError> {
    // SAFETY: `module` is live and `DXC_ENTRY_C` is a NUL-terminated ANSI export name.
    let procedure: FARPROC = unsafe { GetProcAddress(module, PCSTR(DXC_ENTRY_C.as_ptr())) };
    let Some(procedure) = procedure else {
        return Err(DxcError::MissingEntry {
            path: path.display().to_string(),
        });
    };
    // SAFETY: the address comes from `dxcompiler.dll`'s export table and is the documented
    // `DxcCreateInstance` signature (a plain `extern "system"` function pointer).
    let create: CreateInstanceFn = unsafe { std::mem::transmute(procedure) };
    Ok((module, create))
}

/// Read the compiler version through `IDxcVersionInfo` (evidence only; `None` is tolerated).
fn query_version(create: CreateInstanceFn) -> Option<(u32, u32)> {
    let mut raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: `create` is the validated export and the GUID/out-slot are valid.
    let hr = unsafe { create(&CLSID_DxcCompiler, &IDxcCompiler3::IID, &mut raw) };
    if hr.0 < 0 || raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a fresh `IDxcCompiler3` reference owned by `compiler`.
    let compiler: IDxcCompiler3 = unsafe { IDxcCompiler3::from_raw(raw) };
    let info: IDxcVersionInfo = compiler.cast().ok()?;
    let mut major = 0u32;
    let mut minor = 0u32;
    // SAFETY: both out-pointers are valid for the call and the interface is live.
    unsafe { info.GetVersion(&mut major, &mut minor) }.ok()?;
    Some((major, minor))
}

/// A NUL-terminated UTF-16 string.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Read a blob's bytes as text (lossy).
fn blob_text(blob: &IDxcBlob) -> String {
    // SAFETY: the blob is live and `GetBufferSize` takes no pointers.
    let size = unsafe { blob.GetBufferSize() };
    if size == 0 {
        return String::new();
    }
    // SAFETY: the blob is live for the call; pointer/size describe its own allocation.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), size) };
    String::from_utf8_lossy(bytes).trim().to_owned()
}

/// Truncate on a character boundary.
fn truncate(text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compile_arguments_are_the_documented_lib_6_3_line() {
        assert_eq!(
            compile_arguments(super::super::TARGET_PROFILE),
            ["-T", "lib_6_3", "-O3", "-HV", "2018"]
        );
    }

    #[test]
    fn dxil_containers_are_recognised_by_the_dxbc_magic() {
        assert!(is_dxil_container(b"DXBC_and_the_rest"));
        assert!(!is_dxil_container(b"DXIL"));
        assert!(!is_dxil_container(b"DXB"));
        assert!(!is_dxil_container(b""));
    }

    #[test]
    fn the_not_found_message_lists_every_candidate_and_the_override_hint() {
        let error = DxcError::NotFound {
            searched: vec![
                "C:\\missing\\dxcompiler.dll [DX12_DXC_DIR]".to_owned(),
                "dxcompiler.dll [system-search]".to_owned(),
            ],
        };
        let text = error.to_string();
        assert!(text.contains("dxcompiler.dll"), "{text}");
        assert!(text.contains("DX12_DXC_DIR"), "{text}");
        assert!(text.contains("system-search"), "{text}");
    }

    #[test]
    fn the_failure_messages_name_the_call_that_failed() {
        assert!(
            DxcError::LoadFailed {
                path: "x".to_owned(),
                detail: "bad".to_owned(),
            }
            .to_string()
            .contains("loading x failed: bad")
        );
        assert!(
            DxcError::MissingEntry {
                path: "x".to_owned(),
            }
            .to_string()
            .contains("DxcCreateInstance")
        );
        assert!(
            DxcError::CompileFailed {
                hr: 0x8000_4005,
                text: "undeclared identifier".to_owned(),
            }
            .to_string()
            .contains("undeclared identifier")
        );
    }

    #[test]
    fn the_search_starts_with_the_override_then_this_module_then_kits() {
        // Environment-dependent pieces are skipped: the module directory is always present and
        // must appear before any Windows Kits entry.
        let candidates = absolute_candidates();
        let module = candidates
            .iter()
            .position(|candidate| candidate.origin == DxcOrigin::ModuleDirectory)
            .expect("module directory candidate");
        let kits = candidates
            .iter()
            .position(|candidate| candidate.origin == DxcOrigin::WindowsKits);
        if let Some(kits) = kits {
            assert!(
                module < kits,
                "module directory must be tried before Windows Kits"
            );
        }
        assert!(candidates.iter().all(|candidate| {
            candidate
                .path
                .file_name()
                .is_some_and(|name| name == DXC_DLL)
        }));
        assert!(
            candidates.len() >= 2,
            "module dir + workspace tools at minimum"
        );
    }

    #[test]
    fn truncation_stops_on_a_character_boundary() {
        let text = "abc…def".to_owned();
        let cut = truncate(text.clone(), 4);
        assert!(cut.ends_with('…'));
        assert!(cut.len() <= 4 + '…'.len_utf8());
        assert_eq!(truncate("short".to_owned(), 90), "short");
    }
}
