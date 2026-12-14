//! Optional runtime pin for the five AMD FidelityFX binaries (audit gap B4).
//!
//! The owner-approved bundle (`docs/DLL-BUNDLE-NOTICES.md` §2/§8) pins five SDK 2.4.0 files by
//! size, SHA-256, four-part file version and an AMD Authenticode signer. This module turns the
//! **file-identity** part into an opt-in loader gate; the signer and the Authenticode verdict
//! remain release-QA metadata (deploy script + bundle notices §7) and are never evaluated here.
//!
//! * [`PinnedManifest`] is parsed from the canonical JSON block embedded by `build.rs`; there is
//!   no second copy of the pin in source.
//! * [`check_candidate`] hashes a candidate file and reads its `VS_FIXEDFILEINFO` version, then
//!   compares size, SHA-256 and version against the pin.
//! * [`TrustPolicy`] is **Off by default**: an unset `DX12_FFX_TRUST` changes nothing relative to
//!   the hardened path-only loader. `enforce` fails closed with [`crate::FfxError::Trust`] and
//!   `warn` logs the mismatch and loads anyway; both are deliberate operator opt-ins until a
//!   client startup proof exists for the runtime pin.
//!
//! **No system calls that can block inside the Windows module loader.** The frozen
//! `swarm/ffx-trust` gate hung the client after `configureSurface` before printing a single
//! `[ffx-trust]` line; the only non-file-I/O calls in its pre-load check were the OS
//! version-resource APIs (which take the loader lock and may load modules internally). This port
//! replaces them with a pure-Rust PE `VS_FIXEDFILEINFO` parser over the bytes of the file, so
//! the entire gate is `std::fs` reads + SHA-256 + byte parsing. There is no certificate store,
//! CRL/OCSP, HTTP, worker thread, Win32 call or module-loader call in the runtime path. A
//! source-level test fails if one is reintroduced.
//!
//! The DLLs remain AMD-copyrighted, AMD-licensed binaries that are never committed and are not
//! redistributed by this crate. Verification does not grant redistribution rights; the licence
//! caveat in `docs/DLL-BUNDLE-NOTICES.md` §6 still applies.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::str::FromStr;

use redstone_diag::evidence;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::loader::DllSpec;

/// The process environment variable that selects the policy.
pub const POLICY_ENV: &str = "DX12_FFX_TRUST";

/// The only manifest schema this loader understands.
pub const PINNED_SCHEMA: &str = "redstone-fidelityfx-bundle/1";
/// The SDK generation whose provider versions this renderer compiles against.
pub const PINNED_SDK_VERSION: &str = "2.4.0";

/// The extracted canonical manifest (`docs/DLL-BUNDLE-NOTICES.md` §8, written by `build.rs`).
const PINNED_MANIFEST_JSON: &str =
    include_str!(concat!(env!("OUT_DIR"), "/fidelityfx-pinned-manifest.json"));

// ---------------------------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------------------------

/// How strictly a load enforces the pinned manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrustPolicy {
    /// Skip the checks entirely. **Default**: the hardened path-only loader is unchanged.
    #[default]
    Off,
    /// Run every check, log mismatches, and load the candidate anyway (developer diagnostic;
    /// unsupported for releases).
    Warn,
    /// Size + SHA-256 + four-part file version must match; a mismatch is fatal.
    Enforce,
}

impl TrustPolicy {
    /// Resolve `DX12_FFX_TRUST`; unset, empty or invalid values mean [`Self::Off`].
    ///
    /// Off is the safe default while the runtime pin has no client startup proof: an unknown or
    /// typo'd value must not silently turn on a gate that previously hung the client.
    pub fn from_env() -> Self {
        let value = std::env::var(POLICY_ENV).ok();
        Self::resolve(value.as_deref())
    }

    /// Pure resolver so the policy is unit-testable without mutating process state.
    pub fn resolve(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return Self::Off;
        };
        match value.to_ascii_lowercase().as_str() {
            "enforce" => Self::Enforce,
            "warn" => Self::Warn,
            "off" => Self::Off,
            other => {
                evidence(format!(
                    "[ffx-trust] invalid {POLICY_ENV}='{other}' (expected enforce|warn|off); \
                     runtime pin stays off"
                ));
                Self::Off
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Enforce => "enforce",
        }
    }
}

impl fmt::Display for TrustPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------------------------

/// A four-part Windows file version (`a.b.c.d`), compared exactly against the pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileVersion {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub revision: u16,
}

impl fmt::Display for FileVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}.{}.{}.{}",
            self.major, self.minor, self.build, self.revision
        )
    }
}

impl FromStr for FileVersion {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = text.trim().split('.').collect();
        if parts.len() != 4 {
            return Err(format!(
                "expected a four-part version (a.b.c.d), got '{text}'"
            ));
        }
        let mut numbers = [0u16; 4];
        for (slot, part) in numbers.iter_mut().zip(parts) {
            *slot = part
                .parse::<u16>()
                .map_err(|_| format!("version component '{part}' in '{text}' is not a u16"))?;
        }
        Ok(Self {
            major: numbers[0],
            minor: numbers[1],
            build: numbers[2],
            revision: numbers[3],
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------------------------

/// Manifest parse/validation errors. A broken pin is a build/configuration fault, not a DLL fact.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("the pinned manifest is not valid JSON: {0}")]
    Json(String),
    #[error("the pinned manifest {0}")]
    Shape(String),
    #[error("the pinned manifest has the wrong {field}: expected {expected}, got {got}")]
    Value {
        field: &'static str,
        expected: String,
        got: String,
    },
}

fn shape(message: impl Into<String>) -> ManifestError {
    ManifestError::Shape(message.into())
}

fn required<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a Value, ManifestError> {
    map.get(key)
        .ok_or_else(|| shape(format!("is missing required field '{key}'")))
}

fn required_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, ManifestError> {
    required(map, key)?
        .as_str()
        .ok_or_else(|| shape(format!("field '{key}' is not a string")))
}

fn required_u64(map: &Map<String, Value>, key: &str) -> Result<u64, ManifestError> {
    required(map, key)?
        .as_u64()
        .ok_or_else(|| shape(format!("field '{key}' is not a non-negative integer")))
}

fn parse_sha256(text: &str) -> Result<[u8; 32], ManifestError> {
    let text = text.trim();
    if text.len() != 64 || !text.is_ascii() {
        return Err(shape(format!(
            "SHA-256 '{text}' must be 64 hexadecimal characters"
        )));
    }
    let mut bytes = [0u8; 32];
    for (index, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
            .map_err(|_| shape(format!("SHA-256 '{text}' is not hexadecimal")))?;
    }
    Ok(bytes)
}

/// One pinned binary: the deployed name, the SDK name, exact version, size, hash and role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedFile {
    pub target: String,
    pub sdk_name: String,
    pub version: FileVersion,
    pub bytes: u64,
    pub sha256: [u8; 32],
    pub role: String,
}

impl PinnedFile {
    /// `true` when a loader candidate file name is this entry (deployed or canonical SDK name).
    pub fn matches_file_name(&self, name: &str) -> bool {
        self.target.eq_ignore_ascii_case(name) || self.sdk_name.eq_ignore_ascii_case(name)
    }

    pub fn sha256_hex(&self) -> String {
        sha256_hex(&self.sha256)
    }
}

/// The parsed SDK 2.4.0 pin from `docs/DLL-BUNDLE-NOTICES.md` §8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedManifest {
    pub schema: String,
    pub sdk: String,
    pub sdk_version: String,
    pub sdk_release_date: Option<String>,
    /// The signer string is required in the record but remains release-QA metadata: the runtime
    /// gate never evaluates an Authenticode signature.
    pub signer: String,
    pub total_bytes: u64,
    pub files: Vec<PinnedFile>,
}

impl PinnedManifest {
    /// Parse and validate one manifest document.
    pub fn parse(json: &str) -> Result<Self, ManifestError> {
        let value: Value =
            serde_json::from_str(json).map_err(|error| ManifestError::Json(error.to_string()))?;
        Self::from_value(&value)
    }

    fn from_value(value: &Value) -> Result<Self, ManifestError> {
        let map = value
            .as_object()
            .ok_or_else(|| shape("root is not a JSON object"))?;

        let schema = required_str(map, "schema")?;
        if schema != PINNED_SCHEMA {
            return Err(ManifestError::Value {
                field: "schema",
                expected: PINNED_SCHEMA.to_owned(),
                got: schema.to_owned(),
            });
        }
        let sdk = required_str(map, "sdk")?;
        if sdk.is_empty() {
            return Err(shape("field 'sdk' is empty"));
        }
        let sdk_version = required_str(map, "sdkVersion")?;
        if sdk_version != PINNED_SDK_VERSION {
            return Err(ManifestError::Value {
                field: "sdkVersion",
                expected: PINNED_SDK_VERSION.to_owned(),
                got: sdk_version.to_owned(),
            });
        }
        let sdk_release_date = map
            .get("sdkReleaseDate")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let signer = required_str(map, "signer")?;
        if signer.trim().is_empty() {
            return Err(shape("field 'signer' is empty"));
        }
        let total_bytes = required_u64(map, "totalBytes")?;
        let raw_files = required(map, "files")?
            .as_array()
            .ok_or_else(|| shape("field 'files' is not an array"))?;
        if raw_files.len() != 5 {
            return Err(shape(format!(
                "must pin exactly five binaries, found {}",
                raw_files.len()
            )));
        }

        let mut files = Vec::with_capacity(raw_files.len());
        let mut total = 0u64;
        for raw in raw_files {
            let file = raw
                .as_object()
                .ok_or_else(|| shape("every 'files' entry must be an object"))?;
            let target = required_str(file, "target")?.to_owned();
            let sdk_name = required_str(file, "sdkName")?.to_owned();
            if target.is_empty() || sdk_name.is_empty() {
                return Err(shape("a pinned file has an empty target/sdkName"));
            }
            if !target.to_ascii_lowercase().ends_with(".dll")
                || !sdk_name.to_ascii_lowercase().ends_with(".dll")
            {
                return Err(shape(format!(
                    "pinned file '{target}' / '{sdk_name}' is not a .dll"
                )));
            }
            let version = FileVersion::from_str(required_str(file, "version")?)
                .map_err(|error| shape(format!("pinned file '{target}' version: {error}")))?;
            let bytes = required_u64(file, "bytes")?;
            if bytes == 0 {
                return Err(shape(format!("pinned file '{target}' has zero bytes")));
            }
            let sha256 = parse_sha256(required_str(file, "sha256")?)?;
            let role = required_str(file, "role")?.to_owned();
            if role.is_empty() {
                return Err(shape(format!("pinned file '{target}' has an empty role")));
            }
            total = total
                .checked_add(bytes)
                .ok_or_else(|| shape("pinned file sizes overflow u64"))?;
            files.push(PinnedFile {
                target,
                sdk_name,
                version,
                bytes,
                sha256,
                role,
            });
        }

        let mut targets: BTreeMap<String, usize> = BTreeMap::new();
        for (index, file) in files.iter().enumerate() {
            let mut names = vec![file.target.to_ascii_lowercase()];
            let sdk_name = file.sdk_name.to_ascii_lowercase();
            // The deployed target and SDK name are identical for four of the five files; only
            // the loader is a renamed copy. Do not treat that identity as a duplicate pin.
            if sdk_name != names[0] {
                names.push(sdk_name);
            }
            for name in names {
                if let Some(previous) = targets.insert(name.clone(), index) {
                    return Err(shape(format!(
                        "file name '{name}' is pinned twice (entries {previous} and {index})"
                    )));
                }
            }
        }
        if total != total_bytes {
            return Err(ManifestError::Value {
                field: "totalBytes",
                expected: total.to_string(),
                got: total_bytes.to_string(),
            });
        }

        Ok(Self {
            schema: schema.to_owned(),
            sdk: sdk.to_owned(),
            sdk_version: sdk_version.to_owned(),
            sdk_release_date,
            signer: signer.to_owned(),
            total_bytes,
            files,
        })
    }

    /// The canonical pin embedded at build time.
    pub fn embedded() -> Result<&'static Self, String> {
        static MANIFEST: std::sync::OnceLock<Result<PinnedManifest, String>> =
            std::sync::OnceLock::new();
        MANIFEST
            .get_or_init(|| Self::parse(PINNED_MANIFEST_JSON).map_err(|error| error.to_string()))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The one entry a loader spec refers to (matched by deployed/SDK file name).
    pub fn file_for_spec(&self, spec: &DllSpec) -> Result<&PinnedFile, String> {
        let matches: Vec<&PinnedFile> = self
            .files
            .iter()
            .filter(|file| {
                spec.file_names
                    .iter()
                    .any(|name| file.matches_file_name(name))
            })
            .collect();
        match matches.as_slice() {
            [file] => Ok(file),
            [] => Err(format!(
                "the pinned manifest has no entry for the '{}' spec ({:?})",
                spec.key, spec.file_names
            )),
            _ => Err(format!(
                "the pinned manifest has {} entries matching the '{}' spec",
                matches.len(),
                spec.key
            )),
        }
    }

    /// Find an entry by deployed or SDK file name (case-insensitive).
    pub fn file_for_name(&self, name: &str) -> Option<&PinnedFile> {
        self.files.iter().find(|file| file.matches_file_name(name))
    }
}

fn sha256_hex(bytes: &[u8; 32]) -> String {
    use fmt::Write as _;

    let mut text = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(text, "{byte:02X}");
    }
    text
}

// ---------------------------------------------------------------------------------------------
// Facts and checks
// ---------------------------------------------------------------------------------------------

/// What the OS reports about one candidate file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleFacts {
    pub size: u64,
    pub sha256: [u8; 32],
    pub file_version: Result<FileVersion, String>,
}

impl ModuleFacts {
    /// The file-version text for logs (`(unreadable: ...)` when the PE has no version resource).
    pub fn version_text(&self) -> String {
        match &self.file_version {
            Ok(version) => version.to_string(),
            Err(error) => format!("(unreadable: {error})"),
        }
    }
}

/// One candidate verified against the pin. `failures` is empty on success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustCheck {
    pub spec_key: &'static str,
    pub path: String,
    pub policy: TrustPolicy,
    pub expected: PinnedFile,
    pub facts: ModuleFacts,
    pub failures: Vec<String>,
}

impl TrustCheck {
    pub fn ok(&self) -> bool {
        self.failures.is_empty()
    }

    /// `[ffx-trust] ...` evidence for the diagnostic sink (success or policy-downgraded failure).
    pub fn evidence_line(&self) -> String {
        if self.ok() {
            format!(
                "[ffx-trust] {} '{}' OK sha256={} version={} bytes={} policy={}",
                self.spec_key,
                self.path,
                sha256_hex(&self.facts.sha256),
                self.facts.version_text(),
                self.facts.size,
                self.policy
            )
        } else {
            format!(
                "[ffx-trust] {} '{}' FAIL {} (sha256={} version={} bytes={} policy={})",
                self.spec_key,
                self.path,
                self.failures.join("; "),
                sha256_hex(&self.facts.sha256),
                self.facts.version_text(),
                self.facts.size,
                self.policy
            )
        }
    }

    /// The typed loader error for `Enforce`; `None` in `Warn`/`Off`.
    pub fn fail_closed_error(&self) -> Option<crate::FfxError> {
        if self.ok() || self.policy != TrustPolicy::Enforce {
            return None;
        }
        Some(crate::FfxError::Trust {
            dll: self.spec_key,
            reason: format!(
                "'{}' does not match the pinned AMD FidelityFX SDK {} manifest: {}; set \
                 {POLICY_ENV}=off to restore the default path-only load",
                self.path,
                PINNED_SDK_VERSION,
                self.failures.join("; ")
            ),
        })
    }
}

/// Compare one candidate's facts against its pin. Returns every mismatch, not just the first, so
/// one log line explains what to replace.
pub fn check_facts(expected: &PinnedFile, facts: &ModuleFacts) -> Vec<String> {
    let mut failures = Vec::new();
    if facts.size != expected.bytes {
        failures.push(format!(
            "size mismatch (expected {} bytes, got {})",
            expected.bytes, facts.size
        ));
    }
    if facts.sha256 != expected.sha256 {
        failures.push(format!(
            "sha256 mismatch (expected {}, got {})",
            expected.sha256_hex(),
            sha256_hex(&facts.sha256)
        ));
    }
    match &facts.file_version {
        Ok(version) if *version == expected.version => {}
        Ok(version) => failures.push(format!(
            "file version mismatch (expected {}, got {version}); mixed SDK files are rejected",
            expected.version
        )),
        Err(error) => failures.push(format!(
            "no readable four-part file version (expected {}): {error}",
            expected.version
        )),
    }
    failures
}

/// Check one existing candidate file against the embedded pin and the active policy.
///
/// Only file I/O and pure-Rust parsing happen here: a read/parse failure is returned as `Err`
/// so the loader can fail closed (or log, under `warn`).
pub fn check_candidate(
    spec: &'static DllSpec,
    path: &Path,
    policy: TrustPolicy,
) -> Result<TrustCheck, String> {
    let manifest = PinnedManifest::embedded()?;
    let expected = manifest.file_for_spec(spec)?.clone();
    let facts = collect_facts(path)?;
    let failures = check_facts(&expected, &facts);
    Ok(TrustCheck {
        spec_key: spec.key,
        path: path.display().to_string(),
        policy,
        expected,
        facts,
        failures,
    })
}

/// Hash + version facts for `path`.
///
/// **Pure file I/O by design**: `metadata`, a streamed SHA-256 read and a `std::fs::read` whose
/// bytes are parsed as a PE image. This is the whole runtime gate. It performs no Authenticode,
/// certificate, CRL/OCSP, network, worker-thread, Win32 or module-loader operation.
fn collect_facts(path: &Path) -> Result<ModuleFacts, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| format!("cannot stat '{}': {error}", path.display()))?
        .len();
    let sha256 = hash_file(path)?;
    let file_version = read_file_version(path);
    Ok(ModuleFacts {
        size,
        sha256,
        file_version,
    })
}

/// Stream one file through SHA-256 (the upscaler is 57 MB; do not hash it from one buffer).
pub fn hash_file(path: &Path) -> Result<[u8; 32], String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("cannot open '{}': {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1 << 20];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read '{}': {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().into())
}

// ---------------------------------------------------------------------------------------------
// PE `VS_FIXEDFILEINFO` (pure Rust, no OS version-resource API)
// ---------------------------------------------------------------------------------------------

const RT_VERSION: u32 = 16;
const VS_FIXEDFILEINFO_SIGNATURE: u32 = 0xFEEF_04BD;
const VS_FIXEDFILEINFO_BYTES: usize = 52;

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[derive(Debug, Clone, Copy)]
struct PeSection {
    virtual_address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw_pointer: u32,
}

impl PeSection {
    fn file_offset(self, rva: u32) -> Option<usize> {
        let span = self.virtual_size.max(self.raw_size);
        let delta = rva.checked_sub(self.virtual_address)?;
        if delta >= span || delta >= self.raw_size {
            return None;
        }
        self.raw_pointer
            .checked_add(delta)
            .map(|offset| offset as usize)
    }
}

fn rva_to_offset(sections: &[PeSection], rva: u32) -> Option<usize> {
    sections.iter().find_map(|section| section.file_offset(rva))
}

/// The entries of one IMAGE_RESOURCE_DIRECTORY: `(name-or-id, offset-to-data)`.
fn resource_dir_entries(data: &[u8], dir_offset: usize) -> Result<Vec<(u32, u32)>, String> {
    let named = read_u16(data, dir_offset + 12)
        .ok_or_else(|| "the resource directory header is truncated".to_owned())?
        as usize;
    let ids = read_u16(data, dir_offset + 14)
        .ok_or_else(|| "the resource directory header is truncated".to_owned())?
        as usize;
    let count = named
        .checked_add(ids)
        .ok_or_else(|| "the resource directory entry count overflows".to_owned())?;
    let table = dir_offset
        .checked_add(16)
        .ok_or_else(|| "the resource directory offset overflows".to_owned())?;
    let mut entries = Vec::with_capacity(count.min(1024));
    for index in 0..count {
        let entry = index
            .checked_mul(8)
            .and_then(|delta| table.checked_add(delta))
            .ok_or_else(|| "the resource directory entry offset overflows".to_owned())?;
        let name_or_id = read_u32(data, entry)
            .ok_or_else(|| "a resource directory entry is truncated".to_owned())?;
        let offset = read_u32(data, entry + 4)
            .ok_or_else(|| "a resource directory entry is truncated".to_owned())?;
        entries.push((name_or_id, offset));
    }
    Ok(entries)
}

/// Follow a resource directory down to its data entry. Numeric id `1` is preferred at every
/// level (the standard name/language choice); otherwise the first entry is used.
fn resource_data<'a>(
    data: &'a [u8],
    resource_base: usize,
    sections: &[PeSection],
    dir_offset: usize,
    depth: u8,
) -> Result<&'a [u8], String> {
    if depth == 0 {
        return Err("the version resource tree is nested too deeply".to_owned());
    }
    let entries = resource_dir_entries(data, dir_offset)?;
    let Some(&(_, offset)) = entries
        .iter()
        .find(|(name_or_id, _)| *name_or_id == 1)
        .or_else(|| entries.first())
    else {
        return Err("a version resource directory is empty".to_owned());
    };
    if offset & 0x8000_0000 != 0 {
        let next = resource_base
            .checked_add((offset & 0x7FFF_FFFF) as usize)
            .ok_or_else(|| "the resource subdirectory offset overflows".to_owned())?;
        resource_data(data, resource_base, sections, next, depth - 1)
    } else {
        let entry = resource_base
            .checked_add(offset as usize)
            .ok_or_else(|| "the resource data entry offset overflows".to_owned())?;
        let data_rva = read_u32(data, entry)
            .ok_or_else(|| "the version resource data entry is truncated".to_owned())?;
        let size = read_u32(data, entry + 4)
            .ok_or_else(|| "the version resource data entry is truncated".to_owned())?
            as usize;
        let file_offset = rva_to_offset(sections, data_rva).ok_or_else(|| {
            format!("the version resource RVA 0x{data_rva:08X} is not in a raw section")
        })?;
        let end = file_offset
            .checked_add(size)
            .ok_or_else(|| "the version resource size overflows".to_owned())?;
        data.get(file_offset..end)
            .ok_or_else(|| "the version resource extends beyond the end of the file".to_owned())
    }
}

/// Parse the fixed file version out of a VS_VERSIONINFO resource block.
fn parse_version_block(block: &[u8]) -> Result<FileVersion, String> {
    if block.len() < 6 {
        return Err("the VS_VERSION_INFO header is truncated".to_owned());
    }
    let value_length = read_u16(block, 2)
        .ok_or_else(|| "the VS_VERSION_INFO header is truncated".to_owned())?
        as usize;
    let value_type =
        read_u16(block, 4).ok_or_else(|| "the VS_VERSION_INFO header is truncated".to_owned())?;
    if value_type != 0 {
        return Err(format!(
            "VS_VERSION_INFO wType is {value_type}, expected 0 (binary data)"
        ));
    }
    let key: Vec<u16> = "VS_VERSION_INFO\0".encode_utf16().collect();
    let key_bytes_length = key.len() * 2;
    let key_end = 6 + key_bytes_length;
    let actual_key = block
        .get(6..key_end)
        .ok_or_else(|| "the VS_VERSION_INFO key is truncated".to_owned())?;
    let mut expected_key = Vec::with_capacity(key_bytes_length);
    for unit in &key {
        expected_key.extend_from_slice(&unit.to_le_bytes());
    }
    if actual_key != expected_key.as_slice() {
        return Err("the version resource key is not VS_VERSION_INFO".to_owned());
    }
    // The fixed block follows the key on a DWORD boundary.
    let fixed_offset = (key_end + 3) & !3;
    if value_length < VS_FIXEDFILEINFO_BYTES {
        return Err(format!(
            "the VS_FIXEDFILEINFO value is {value_length} bytes, expected at least \
             {VS_FIXEDFILEINFO_BYTES}"
        ));
    }
    let signature = read_u32(block, fixed_offset)
        .ok_or_else(|| "the VS_FIXEDFILEINFO block is truncated".to_owned())?;
    if signature != VS_FIXEDFILEINFO_SIGNATURE {
        return Err(format!(
            "the version block signature is 0x{signature:08X}, not VS_FIXEDFILEINFO"
        ));
    }
    let file_version_ms = read_u32(block, fixed_offset + 8)
        .ok_or_else(|| "the VS_FIXEDFILEINFO block is truncated".to_owned())?;
    let file_version_ls = read_u32(block, fixed_offset + 12)
        .ok_or_else(|| "the VS_FIXEDFILEINFO block is truncated".to_owned())?;
    Ok(FileVersion {
        major: (file_version_ms >> 16) as u16,
        minor: (file_version_ms & 0xFFFF) as u16,
        build: (file_version_ls >> 16) as u16,
        revision: (file_version_ls & 0xFFFF) as u16,
    })
}

/// Parse the four-part file version directly from a PE image's `RT_VERSION` resource.
///
/// This is a deliberately small, read-only PE reader: DOS/PE headers → section table → resource
/// directory → `RT_VERSION` (16) → name → language → `VS_FIXEDFILEINFO.dwFileVersion`. No Win32
/// API, module load or lock is involved.
pub fn pe_file_version(data: &[u8]) -> Result<FileVersion, String> {
    if data.len() < 0x40 {
        return Err("not a PE image: the DOS header is truncated".to_owned());
    }
    if &data[..2] != b"MZ" {
        return Err("not a PE image: missing MZ signature".to_owned());
    }
    let pe_offset = read_u32(data, 0x3C)
        .ok_or_else(|| "not a PE image: the DOS header is truncated".to_owned())?
        as usize;
    if read_u32(data, pe_offset) != Some(0x0000_4550) {
        return Err("not a PE image: missing PE signature".to_owned());
    }
    let coff = pe_offset
        .checked_add(4)
        .ok_or_else(|| "the PE offset overflows".to_owned())?;
    let section_count =
        read_u16(data, coff + 2).ok_or_else(|| "the COFF header is truncated".to_owned())? as usize;
    let optional_size = read_u16(data, coff + 16)
        .ok_or_else(|| "the COFF header is truncated".to_owned())? as usize;
    let optional = coff
        .checked_add(20)
        .ok_or_else(|| "the optional header offset overflows".to_owned())?;
    let magic =
        read_u16(data, optional).ok_or_else(|| "the optional header is truncated".to_owned())?;
    let (directory_count_offset, directories_offset) = match magic {
        0x010B => (optional + 92, optional + 96),
        0x020B => (optional + 108, optional + 112),
        other => {
            return Err(format!(
                "unsupported PE optional-header magic 0x{other:04X}"
            ));
        }
    };
    let directory_count = read_u32(data, directory_count_offset)
        .ok_or_else(|| "the optional header is truncated".to_owned())?;
    if directory_count < 3 {
        return Err("the PE has no resource data directory".to_owned());
    }
    let resource_rva = read_u32(data, directories_offset + 2 * 8)
        .ok_or_else(|| "the data directories are truncated".to_owned())?;
    let resource_size = read_u32(data, directories_offset + 2 * 8 + 4)
        .ok_or_else(|| "the data directories are truncated".to_owned())?;
    if resource_rva == 0 || resource_size == 0 {
        return Err("the PE has no resource data directory".to_owned());
    }

    let section_table = optional
        .checked_add(optional_size)
        .ok_or_else(|| "the section table offset overflows".to_owned())?;
    let mut sections = Vec::with_capacity(section_count.min(256));
    for index in 0..section_count {
        let header = index
            .checked_mul(40)
            .and_then(|delta| section_table.checked_add(delta))
            .ok_or_else(|| "the section table offset overflows".to_owned())?;
        sections.push(PeSection {
            virtual_size: read_u32(data, header + 8)
                .ok_or_else(|| "a section header is truncated".to_owned())?,
            virtual_address: read_u32(data, header + 12)
                .ok_or_else(|| "a section header is truncated".to_owned())?,
            raw_size: read_u32(data, header + 16)
                .ok_or_else(|| "a section header is truncated".to_owned())?,
            raw_pointer: read_u32(data, header + 20)
                .ok_or_else(|| "a section header is truncated".to_owned())?,
        });
    }
    let resource_base = rva_to_offset(&sections, resource_rva)
        .ok_or_else(|| "the resource directory RVA is not in a raw section".to_owned())?;
    let root_entries = resource_dir_entries(data, resource_base)?;
    let Some(&(_, type_offset)) = root_entries
        .iter()
        .find(|(name_or_id, _)| *name_or_id == RT_VERSION)
    else {
        return Err("the PE has no RT_VERSION resource".to_owned());
    };
    if type_offset & 0x8000_0000 == 0 {
        return Err("the RT_VERSION resource is not a directory".to_owned());
    }
    let type_dir = resource_base
        .checked_add((type_offset & 0x7FFF_FFFF) as usize)
        .ok_or_else(|| "the RT_VERSION directory offset overflows".to_owned())?;
    let block = resource_data(data, resource_base, &sections, type_dir, 3)?;
    parse_version_block(block)
}

fn read_file_version(path: &Path) -> Result<FileVersion, String> {
    let data = std::fs::read(path)
        .map_err(|error| format!("cannot read '{}': {error}", path.display()))?;
    pe_file_version(&data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::{DENOISER_DLL, FRAMEGEN_DLL, LOADER_DLL, RADIANCECACHE_DLL, UPSCALER_DLL};

    fn embedded() -> &'static PinnedManifest {
        PinnedManifest::embedded().expect("the embedded canonical manifest must parse")
    }

    fn facts_for(file: &PinnedFile) -> ModuleFacts {
        ModuleFacts {
            size: file.bytes,
            sha256: file.sha256,
            file_version: Ok(file.version),
        }
    }

    fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("redstone-ffx-trust-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("create temp dir '{}': {error}", dir.display()));
        let path = dir.join("candidate.bin");
        std::fs::write(&path, bytes).expect("write temp candidate");
        path
    }

    #[test]
    fn the_embedded_manifest_pins_sdk_2_4_0_and_all_five_binaries() {
        let manifest = embedded();
        assert_eq!(manifest.schema, PINNED_SCHEMA);
        assert_eq!(manifest.sdk_version, PINNED_SDK_VERSION);
        assert!(manifest.signer.contains("Advanced Micro Devices"));
        assert_eq!(manifest.total_bytes, 97_176_912);
        assert_eq!(manifest.files.len(), 5);

        let expected = [
            (
                "amd_fidelityfx_dx12.dll",
                "amd_fidelityfx_loader_dx12.dll",
                "2.3.0.4555",
                39_184u64,
                "E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB",
                "loader",
            ),
            (
                "amd_fidelityfx_upscaler_dx12.dll",
                "amd_fidelityfx_upscaler_dx12.dll",
                "4.1.2.4555",
                57_664_272,
                "AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE",
                "upscaler",
            ),
            (
                "amd_fidelityfx_denoiser_dx12.dll",
                "amd_fidelityfx_denoiser_dx12.dll",
                "1.2.1.4555",
                8_993_552,
                "4CA5182D5C8A855441E0C82673716E4776F9AFCFADFDB4225D2FC6113B0F853C",
                "denoiser",
            ),
            (
                "amd_fidelityfx_framegeneration_dx12.dll",
                "amd_fidelityfx_framegeneration_dx12.dll",
                "4.0.2.4555",
                29_679_376,
                "E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6",
                "framegen",
            ),
            (
                "amd_fidelityfx_radiancecache_dx12.dll",
                "amd_fidelityfx_radiancecache_dx12.dll",
                "0.9.0.4555",
                800_528,
                "C87394EBF928E681CD66BEA3A3A90E9CE43D0B8682FC8A404BA4512B38D88F50",
                "radiancecache",
            ),
        ];
        for (target, sdk_name, version, bytes, sha, key) in expected {
            let file = manifest
                .file_for_name(target)
                .unwrap_or_else(|| panic!("{target} must be pinned"));
            assert_eq!(file.sdk_name, sdk_name);
            assert_eq!(file.version.to_string(), version);
            assert_eq!(file.bytes, bytes);
            assert_eq!(file.sha256_hex(), sha);
            let spec = match key {
                "loader" => &LOADER_DLL,
                "upscaler" => &UPSCALER_DLL,
                "denoiser" => &DENOISER_DLL,
                "framegen" => &FRAMEGEN_DLL,
                "radiancecache" => &RADIANCECACHE_DLL,
                _ => unreachable!(),
            };
            assert_eq!(manifest.file_for_spec(spec).unwrap().target, target);
        }
        // The deployed loader alias and the canonical SDK name resolve to the same entry.
        assert!(
            std::ptr::eq(
                manifest.file_for_name("amd_fidelityfx_dx12.dll").unwrap(),
                manifest
                    .file_for_name("amd_fidelityfx_loader_dx12.dll")
                    .unwrap()
            ),
            "the loader alias must not be a distinct pin"
        );
    }

    #[test]
    fn every_pin_is_a_four_part_version_and_the_sizes_sum() {
        let manifest = embedded();
        assert_eq!(
            manifest.files.iter().map(|file| file.bytes).sum::<u64>(),
            manifest.total_bytes
        );
        for file in &manifest.files {
            assert_eq!(file.version.revision, 4555, "{} build", file.target);
            let text = file.version.to_string();
            assert_eq!(
                FileVersion::from_str(&text).unwrap(),
                file.version,
                "version round-trip"
            );
        }
    }

    #[test]
    fn manifest_parsing_rejects_wrong_shape_and_values() {
        let valid = serde_json::json!({
            "schema": PINNED_SCHEMA,
            "sdk": "AMD FidelityFX SDK",
            "sdkVersion": PINNED_SDK_VERSION,
            "signer": "CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US",
            "totalBytes": 5,
            "files": (1..=5).map(|n| serde_json::json!({
                "target": format!("file{n}.dll"),
                "sdkName": format!("sdk{n}.dll"),
                "version": "1.2.3.4555",
                "bytes": 1,
                "sha256": "00".repeat(32),
                "role": "test"
            })).collect::<Vec<_>>()
        });
        let parse = |value: &serde_json::Value| PinnedManifest::from_value(value);
        assert!(parse(&valid).is_ok());

        let mut wrong_schema = valid.clone();
        wrong_schema["schema"] = serde_json::json!("other/1");
        assert!(parse(&wrong_schema).is_err());

        let mut wrong_sdk = valid.clone();
        wrong_sdk["sdkVersion"] = serde_json::json!("2.3.0");
        assert!(parse(&wrong_sdk).is_err());

        let mut four_files = valid.clone();
        four_files["files"].as_array_mut().unwrap().pop();
        four_files["totalBytes"] = serde_json::json!(1);
        assert!(parse(&four_files).is_err());

        let mut duplicate = valid.clone();
        duplicate["files"][1]["target"] = duplicate["files"][0]["target"].clone();
        duplicate["files"][1]["sdkName"] = duplicate["files"][0]["sdkName"].clone();
        assert!(parse(&duplicate).is_err());

        let mut bad_hash = valid.clone();
        bad_hash["files"][0]["sha256"] = serde_json::json!("zz".repeat(32));
        assert!(parse(&bad_hash).is_err());

        let mut bad_version = valid.clone();
        bad_version["files"][0]["version"] = serde_json::json!("1.2.3");
        assert!(parse(&bad_version).is_err());

        let mut bad_total = valid.clone();
        bad_total["totalBytes"] = serde_json::json!(99);
        assert!(parse(&bad_total).is_err());

        assert!(PinnedManifest::parse("{not json").is_err());
        assert!(PinnedManifest::parse("[]").is_err());
    }

    #[test]
    fn the_policy_is_off_by_default_and_on_garbage() {
        assert_eq!(TrustPolicy::resolve(None), TrustPolicy::Off);
        assert_eq!(TrustPolicy::resolve(Some("")), TrustPolicy::Off);
        assert_eq!(TrustPolicy::resolve(Some("   ")), TrustPolicy::Off);
        assert_eq!(TrustPolicy::resolve(Some("off")), TrustPolicy::Off);
        assert_eq!(TrustPolicy::resolve(Some("enforce")), TrustPolicy::Enforce);
        assert_eq!(TrustPolicy::resolve(Some("WARN")), TrustPolicy::Warn);
        assert_eq!(TrustPolicy::resolve(Some(" off ")), TrustPolicy::Off);
        // The safe default must win over a typo: never silently enable the pin.
        assert_eq!(TrustPolicy::resolve(Some("skip")), TrustPolicy::Off);
        assert_eq!(TrustPolicy::default(), TrustPolicy::Off);
        assert_eq!(TrustPolicy::Off.to_string(), "off");
    }

    #[test]
    fn the_sha256_helper_matches_the_published_vectors() {
        let digest = |bytes: &[u8]| {
            let mut hasher = Sha256::new();
            hasher.update(bytes);
            let digest: [u8; 32] = hasher.finalize().into();
            sha256_hex(&digest)
        };
        assert_eq!(
            digest(b""),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        assert_eq!(
            digest(b"abc"),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
    }

    #[test]
    fn a_matching_candidate_has_no_failures_and_a_mismatch_names_every_field() {
        let manifest = embedded();
        let file = manifest
            .file_for_name("amd_fidelityfx_upscaler_dx12.dll")
            .unwrap();
        let good = facts_for(file);
        assert!(check_facts(file, &good).is_empty());

        let mut wrong = good.clone();
        wrong.size += 1;
        wrong.sha256[0] ^= 0xFF;
        wrong.file_version = Ok(FileVersion::from_str("4.1.2.4000").unwrap());
        let failures = check_facts(file, &wrong);
        assert_eq!(failures.len(), 3, "{failures:?}");
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("size mismatch"))
        );
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("sha256 mismatch"))
        );
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("file version mismatch"))
        );
    }

    #[test]
    fn mixed_sdk_versions_are_rejected() {
        let manifest = embedded();
        let denoiser = manifest
            .file_for_name("amd_fidelityfx_denoiser_dx12.dll")
            .unwrap();

        // A 1.2.1 provider from another SDK build is a version mismatch, even if a caller somehow
        // got a matching hash past the loader.
        let mut mixed = facts_for(denoiser);
        mixed.file_version = Ok(FileVersion::from_str("1.2.1.4000").unwrap());
        let failures = check_facts(denoiser, &mixed);
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("mixed SDK files are rejected")),
            "{failures:?}"
        );
    }

    #[test]
    fn check_candidate_hashes_the_actual_file_and_rejects_a_text_file() {
        let path = temp_file("text", b"this is not an AMD DLL");
        let started = std::time::Instant::now();
        let check = check_candidate(&UPSCALER_DLL, &path, TrustPolicy::Enforce).unwrap();
        // The gate is a stat + SHA-256 + in-memory PE parse; nothing here may touch
        // Authenticode, the certificate store, the module loader or the network.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "a rejected file must not enter any crypto phase: {:?}",
            started.elapsed()
        );
        assert!(!check.ok());
        assert_eq!(check.facts.size, b"this is not an AMD DLL".len() as u64);
        assert!(
            check
                .failures
                .iter()
                .any(|failure| failure.contains("sha256 mismatch")),
            "{:?}",
            check.failures
        );
        assert!(
            check
                .failures
                .iter()
                .any(|failure| failure.contains("file version")),
            "{:?}",
            check.failures
        );
        assert!(check.evidence_line().starts_with("[ffx-trust] upscaler"));
        let error = check.fail_closed_error().expect("enforce must fail closed");
        assert!(
            error
                .to_string()
                .contains("pinned AMD FidelityFX SDK 2.4.0")
        );
        let warn = check_candidate(&UPSCALER_DLL, &path, TrustPolicy::Warn).unwrap();
        assert!(
            warn.fail_closed_error().is_none(),
            "warn must not fail closed"
        );
        let off = check_candidate(&UPSCALER_DLL, &path, TrustPolicy::Off).unwrap();
        assert!(
            off.fail_closed_error().is_none(),
            "off must not fail closed"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Build a minimal PE32+ image whose `.rsrc` section has a standard
    /// `RT_VERSION(16) -> name(1) -> language(0x0409)` resource with one VS_VERSIONINFO block.
    fn synthetic_pe(major: u16, minor: u16, build: u16, revision: u16) -> Vec<u8> {
        let pe_offset = 0x40usize;
        let optional = pe_offset + 4 + 20;
        let optional_size = 0xF0usize;
        let section_table = optional + optional_size;
        let raw_pointer = 0x200usize;
        let raw_size = 0x200usize;
        let resource_rva = 0x1000u32;
        let mut image = vec![0u8; raw_pointer + raw_size];
        image[..2].copy_from_slice(b"MZ");
        image[0x3C..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());
        image[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
        // COFF: one section, 0xF0-byte optional header.
        image[pe_offset + 6..pe_offset + 8].copy_from_slice(&1u16.to_le_bytes());
        image[pe_offset + 20..pe_offset + 22]
            .copy_from_slice(&(optional_size as u16).to_le_bytes());
        // Optional header: PE32+, 16 data directories, resource directory at index 2.
        image[optional..optional + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
        image[optional + 108..optional + 112].copy_from_slice(&16u32.to_le_bytes());
        let directories = optional + 112;
        image[directories + 16..directories + 20].copy_from_slice(&resource_rva.to_le_bytes());
        image[directories + 20..directories + 24].copy_from_slice(&(0x100u32).to_le_bytes());
        // Section header: .rsrc at RVA 0x1000, raw at 0x200.
        image[section_table..section_table + 5].copy_from_slice(b".rsrc");
        image[section_table + 8..section_table + 12]
            .copy_from_slice(&(raw_size as u32).to_le_bytes());
        image[section_table + 12..section_table + 16].copy_from_slice(&resource_rva.to_le_bytes());
        image[section_table + 16..section_table + 20]
            .copy_from_slice(&(raw_size as u32).to_le_bytes());
        image[section_table + 20..section_table + 24]
            .copy_from_slice(&(raw_pointer as u32).to_le_bytes());

        let rsrc = raw_pointer;
        // root dir: one ID entry = 16 -> subdir at 0x18
        image[rsrc + 14..rsrc + 16].copy_from_slice(&1u16.to_le_bytes());
        image[rsrc + 16..rsrc + 20].copy_from_slice(&RT_VERSION.to_le_bytes());
        image[rsrc + 20..rsrc + 24].copy_from_slice(&0x8000_0018u32.to_le_bytes());
        // type dir: one ID entry = 1 -> subdir at 0x30
        image[rsrc + 0x18 + 14..rsrc + 0x18 + 16].copy_from_slice(&1u16.to_le_bytes());
        image[rsrc + 0x28..rsrc + 0x2C].copy_from_slice(&1u32.to_le_bytes());
        image[rsrc + 0x2C..rsrc + 0x30].copy_from_slice(&0x8000_0030u32.to_le_bytes());
        // name dir: one ID entry = 0x0409 -> data entry at 0x50
        image[rsrc + 0x30 + 14..rsrc + 0x30 + 16].copy_from_slice(&1u16.to_le_bytes());
        image[rsrc + 0x40..rsrc + 0x44].copy_from_slice(&0x0409u32.to_le_bytes());
        image[rsrc + 0x44..rsrc + 0x48].copy_from_slice(&0x50u32.to_le_bytes());

        // VS_VERSIONINFO: header + UTF-16 key + DWORD-aligned VS_FIXEDFILEINFO.
        let mut version = Vec::new();
        version.extend_from_slice(&0u16.to_le_bytes()); // wLength (unused by the parser)
        version.extend_from_slice(&(VS_FIXEDFILEINFO_BYTES as u16).to_le_bytes());
        version.extend_from_slice(&0u16.to_le_bytes()); // wType = binary
        for unit in "VS_VERSION_INFO\0".encode_utf16() {
            version.extend_from_slice(&unit.to_le_bytes());
        }
        while version.len() % 4 != 0 {
            version.push(0);
        }
        let mut fixed = [0u8; VS_FIXEDFILEINFO_BYTES];
        fixed[0..4].copy_from_slice(&VS_FIXEDFILEINFO_SIGNATURE.to_le_bytes());
        fixed[4..8].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        fixed[8..12].copy_from_slice(&(((major as u32) << 16) | minor as u32).to_le_bytes());
        fixed[12..16].copy_from_slice(&(((build as u32) << 16) | revision as u32).to_le_bytes());
        version.extend_from_slice(&fixed);
        assert_eq!(version.len(), 92);

        let data_rva = resource_rva + 0x60;
        image[rsrc + 0x50..rsrc + 0x54].copy_from_slice(&data_rva.to_le_bytes());
        image[rsrc + 0x54..rsrc + 0x58].copy_from_slice(&(version.len() as u32).to_le_bytes());
        image[rsrc + 0x60..rsrc + 0x60 + version.len()].copy_from_slice(&version);
        image
    }

    #[test]
    fn the_pe_parser_reads_the_four_part_version_from_a_synthetic_image() {
        let pe = synthetic_pe(4, 1, 2, 4555);
        assert_eq!(
            pe_file_version(&pe).unwrap(),
            FileVersion {
                major: 4,
                minor: 1,
                build: 2,
                revision: 4555
            }
        );
        assert_eq!(pe_file_version(&pe).unwrap().to_string(), "4.1.2.4555");
    }

    #[test]
    fn the_pe_parser_rejects_malformed_input_without_panicking() {
        assert!(pe_file_version(b"").is_err());
        assert!(pe_file_version(b"not a dll").is_err());
        let mut truncated = synthetic_pe(1, 2, 3, 4);
        // The version block ends at 0x2BC; cutting into it must be an error.
        truncated.truncate(0x280);
        assert!(pe_file_version(&truncated).is_err());

        let mut bad_signature = synthetic_pe(1, 2, 3, 4);
        // The fixed info starts at raw 0x200 + 0x60 + 40 = 0x288.
        bad_signature[0x288..0x28C].copy_from_slice(&0xDEADBEEFu32.to_le_bytes());
        assert!(pe_file_version(&bad_signature).is_err());

        let mut no_resource = synthetic_pe(1, 2, 3, 4);
        let directories = 0x40 + 4 + 20 + 112;
        no_resource[directories + 16..directories + 24].fill(0);
        assert!(pe_file_version(&no_resource).is_err());

        // Every truncation must be an Err, never a panic.
        let pe = synthetic_pe(1, 2, 3, 4);
        for length in 0..pe.len() {
            let _ = pe_file_version(&pe[..length]);
        }
    }

    #[test]
    fn the_runtime_trust_path_has_no_crypto_network_or_loader_calls() {
        // The frozen in-client gate called the OS version-resource API (it grabs the module
        // loader lock and may load libraries internally), and the earlier Authenticode revisions
        // hung the same way. This source-level guard keeps the ported gate to file I/O + pure
        // Rust: no signature/certificate API, no HTTP, no worker thread, no Win32 crate, no
        // module-loader entry point. The literals are split so this test's own text does not
        // match.
        let source = include_str!("trust.rs");
        for forbidden in [
            concat!("Win", "VerifyTrust"),
            concat!("Crypt", "QueryObject"),
            concat!("Crypt", "MsgGetParam"),
            concat!("Cert", "FindCertificateInStore"),
            concat!("Cert", "GetNameStringW"),
            concat!("Win", "Http"),
            concat!("std::", "net"),
            concat!("Load", "Library"),
            concat!("Search", "PathW"),
            concat!("GetFile", "VersionInfo"),
            concat!("Ver", "QueryValue"),
            concat!("GetModule", "Handle"),
            concat!("GetModule", "FileName"),
            concat!("GetProc", "Address"),
            concat!("windows::", "Win32"),
            concat!("thread::", "spawn"),
        ] {
            assert!(
                !source.contains(forbidden),
                "the runtime trust gate must not reference '{forbidden}'"
            );
        }
    }

    /// Opt-in end-to-end check against the real installed SDK 2.4.0 files (no GPU/client needed):
    ///
    /// ```text
    /// DX12_FFX_TRUST_TEST_DIR=<instance>\dx12mod \
    ///   cargo test -p redstone-ffx --lib trust::tests::the_real_bundle -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "set DX12_FFX_TRUST_TEST_DIR to a directory with the five signed AMD DLLs"]
    fn the_real_bundle_matches_the_pinned_manifest() {
        let dir = std::env::var("DX12_FFX_TRUST_TEST_DIR")
            .expect("set DX12_FFX_TRUST_TEST_DIR to the dx12mod directory");
        let manifest = embedded();
        let started = std::time::Instant::now();
        for spec in [
            &LOADER_DLL,
            &UPSCALER_DLL,
            &DENOISER_DLL,
            &FRAMEGEN_DLL,
            &RADIANCECACHE_DLL,
        ] {
            let file = manifest.file_for_spec(spec).unwrap();
            let path = Path::new(&dir).join(&file.target);
            let check = check_candidate(spec, &path, TrustPolicy::Enforce)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            eprintln!("{}", check.evidence_line());
            assert!(check.ok(), "{}: {:?}", path.display(), check.failures);
            assert_eq!(check.facts.size, file.bytes);
            assert_eq!(check.facts.file_version, Ok(file.version));
        }
        // 97 MB of hashing, five PE parses and five hash reads. This bound is wide enough for a
        // cold disk but would catch anything beyond file I/O blocking the gate.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "the file-identity gate took {:?}; something beyond file I/O is running",
            started.elapsed()
        );
    }
}
