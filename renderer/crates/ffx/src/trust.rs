//! Signed-DLL trust and version pin for the five AMD FidelityFX binaries (audit gap B4).
//!
//! The owner-approved bundle (`docs/DLL-BUNDLE-NOTICES.md` §2/§8) pins five SDK 2.4.0 files by
//! size, SHA-256, four-part file version and Authenticode signer. This module turns that record
//! into the loader's runtime policy:
//!
//! * [`PinnedManifest`] is parsed from the canonical JSON block embedded by `build.rs`; there is
//!   no second copy of the pin in source.
//! * [`check_candidate`] hashes a candidate file, reads its `VS_FIXEDFILEINFO` version and asks
//!   Windows for an Authenticode signature, then compares all four against the pin.
//! * [`TrustPolicy`] is `enforce` by default: a mismatch is a typed [`crate::FfxError::Trust`]
//!   and the DLL is **not** loaded. `warn` logs and loads (operator escape hatch for a
//!   user-supplied, differently pinned SDK); `off` skips the checks (development only). Both are
//!   documented as unsupported for release builds.
//! * [`provider_version_matches`] pins the provider handle: the low 32 bits of the
//!   `ffxQuery(GetProviderVersion)`/`GetVersions` id must equal the SDK 2.4.0 FFX API version of
//!   that effect, so a mixed SDK cannot serve a context even if the file checks were bypassed.
//!
//! The Authenticode phase is **offline and bounded**: one `WinVerifyTrust` pass with
//! `WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE` (no network chain/CRL fetch), no
//! retry, and a [`AUTHENTICODE_TIMEOUT`] wall-clock backstop on a worker thread. A hash/version
//! mismatch short-circuits before the signature phase. This is a direct response to the
//! 2026-12-14 in-client startup hang (commit 6777c58), whose only unbounded network path was the
//! online retry; see `docs/FFX-TRUST-2026-12-14.md`.
//!
//! The DLLs remain AMD-copyrighted, AMD-licensed binaries that are never committed and are not
//! redistributed by this crate. Verification does not grant redistribution rights; the licence
//! caveat in `docs/DLL-BUNDLE-NOTICES.md` §6 still applies.
//!
//! Status for Java: [`summary`] is appended to the existing `dx12GetFsr4Status` string
//! (`ffx trust: enforce ok ...`), so no ABI symbol is added.

#![allow(unsafe_code)] // WinVerifyTrust / CryptQueryObject / version resources are Win32 calls.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::str::FromStr;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use redstone_diag::evidence;

use crate::api::{
    FFX_DENOISER_VERSION, FFX_FRAMEGENERATION_VERSION, FFX_RADIANCECACHE_VERSION,
    FFX_UPSCALER_VERSION,
};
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustPolicy {
    /// Hash + size + file version + AMD Authenticode signer must match; a mismatch is fatal.
    Enforce,
    /// Run every check, log mismatches, and load the candidate anyway (user-supplied SDK of a
    /// different pin; unsupported for releases).
    Warn,
    /// Skip the checks entirely (development only).
    Off,
}

impl TrustPolicy {
    /// Resolve `DX12_FFX_TRUST`; unset/invalid values fail closed to [`Self::Enforce`].
    pub fn from_env() -> Self {
        let value = std::env::var(POLICY_ENV).ok();
        Self::resolve(value.as_deref())
    }

    /// Pure resolver so the policy is unit-testable without mutating process state.
    pub fn resolve(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return Self::Enforce;
        };
        match value.to_ascii_lowercase().as_str() {
            "enforce" => Self::Enforce,
            "warn" => Self::Warn,
            "off" => Self::Off,
            other => {
                evidence(format!(
                    "[ffx-trust] invalid {POLICY_ENV}='{other}' (expected enforce|warn|off); \
                     failing closed to enforce"
                ));
                Self::Enforce
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enforce => "enforce",
            Self::Warn => "warn",
            Self::Off => "off",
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
// Signer
// ---------------------------------------------------------------------------------------------

/// The AMD signer attributes the bundle record pins (e.g. `CN=Advanced Micro Devices, O=...`).
///
/// Comparison is structural (attribute subset, case-insensitive keys and values) rather than a
/// byte comparison of `CertGetNameString` output, whose escaping/order is a Windows detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerSubject {
    attributes: Vec<(String, String)>,
}

impl SignerSubject {
    /// Parse an X.500/RDN subject string as PowerShell's `SignerCertificate.Subject` prints it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut attributes = Vec::new();
        for part in text.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (key, value) = part
                .split_once('=')
                .ok_or_else(|| format!("signer attribute '{part}' is not a KEY=value pair"))?;
            let key = key.trim().to_ascii_uppercase();
            let value = value.trim().trim_matches('"').trim().to_owned();
            if key.is_empty() || value.is_empty() {
                return Err(format!("signer attribute '{part}' has an empty key/value"));
            }
            attributes.push((key, value));
        }
        if attributes.is_empty() {
            return Err("signer subject is empty".to_owned());
        }
        Ok(Self { attributes })
    }

    /// `true` when every pinned attribute is present with the same value.
    pub fn matches(&self, expected: &Self) -> bool {
        expected.attributes.iter().all(|(key, value)| {
            self.attributes
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
                .is_some_and(|(_, candidate)| candidate.eq_ignore_ascii_case(value))
        })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Display for SignerSubject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, (key, value)) in self.attributes.iter().enumerate() {
            if index > 0 {
                formatter.write_str(", ")?;
            }
            write!(formatter, "{key}={value}")?;
        }
        Ok(())
    }
}

/// The outcome of the Authenticode check for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignerStatus {
    /// The signature chain verified and the embedded signer certificate was read.
    Valid { subject: SignerSubject },
    /// The file has no embedded Authenticode signature.
    Unsigned,
    /// The signature is present but invalid, distrusted, expired/untrusted, or unreadable.
    Invalid { code: u32, message: String },
    /// `WinVerifyTrust`/certificate APIs could not be used at all (normally impossible on the
    /// supported Windows target; treated as a failure by the enforce policy).
    Unavailable { reason: String },
    /// Not evaluated because an earlier pin field (size/SHA-256) already failed. The binary is
    /// rejected by that field, so spending time in the Authenticode/chain code would only widen
    /// the startup failure window.
    Skipped { reason: String },
}

impl SignerStatus {
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. })
    }

    fn describe(&self) -> String {
        match self {
            Self::Valid { subject } => format!("valid ({subject})"),
            Self::Unsigned => "unsigned (no Authenticode signature)".to_owned(),
            Self::Invalid { code, message } => format!("invalid (0x{code:08X}: {message})"),
            Self::Unavailable { reason } => format!("unavailable ({reason})"),
            Self::Skipped { reason } => format!("skipped ({reason})"),
        }
    }
}

impl fmt::Display for SignerStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.describe())
    }
}

/// Human-readable meaning for the WinVerifyTrust status codes callers actually hit.
pub fn trust_status_text(status: i32) -> String {
    match status as u32 {
        0x800B_0100 => "TRUST_E_NOSIGNATURE: no signature".to_owned(),
        0x800B_0001 => "TRUST_E_PROVIDER_UNKNOWN: no trust provider".to_owned(),
        0x800B_0002 => "TRUST_E_ACTION_UNKNOWN: unknown action".to_owned(),
        0x800B_0003 => "TRUST_E_SUBJECT_FORM_UNKNOWN: unsupported subject form".to_owned(),
        0x800B_0004 => "TRUST_E_SUBJECT_NOT_TRUSTED: subject not trusted".to_owned(),
        0x800B_0101 => "CERT_E_EXPIRED: signing certificate expired".to_owned(),
        0x800B_0109 => "CERT_E_UNTRUSTEDROOT: untrusted root".to_owned(),
        0x800B_010A => "CERT_E_CHAINING: certificate chain could not be built".to_owned(),
        0x800B_0111 => "TRUST_E_EXPLICIT_DISTRUST: explicitly distrusted".to_owned(),
        0x8009_6010 => "TRUST_E_BAD_DIGEST: file data does not match the signature".to_owned(),
        0x8009_2010 => "CRYPT_E_REVOKED: certificate revoked".to_owned(),
        other => format!("WinVerifyTrust failed (0x{other:08X})"),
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
    pub signer: SignerSubject,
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
        let signer = SignerSubject::parse(required_str(map, "signer")?)
            .map_err(|error| shape(format!("signer is invalid: {error}")))?;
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
            signer,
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
    pub signer: SignerStatus,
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
                "[ffx-trust] {} '{}' OK sha256={} version={} bytes={} signer={} policy={}",
                self.spec_key,
                self.path,
                sha256_hex(&self.facts.sha256),
                self.facts.version_text(),
                self.facts.size,
                self.facts.signer,
                self.policy
            )
        } else {
            format!(
                "[ffx-trust] {} '{}' FAIL {} (sha256={} version={} bytes={} signer={} policy={})",
                self.spec_key,
                self.path,
                self.failures.join("; "),
                sha256_hex(&self.facts.sha256),
                self.facts.version_text(),
                self.facts.size,
                self.facts.signer,
                self.policy
            )
        }
    }

    /// The compact segment used by the Java-visible status line (`loader=2.3.0.4555 ok`).
    pub fn status_segment(&self) -> String {
        let version = self
            .facts
            .file_version
            .as_ref()
            .map_or_else(|_| self.expected.version.to_string(), ToString::to_string);
        format!(
            "{}={} {}",
            self.spec_key,
            version,
            if self.ok() { "ok" } else { "FAIL" }
        )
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
                 {POLICY_ENV}=warn|off only for a trusted local SDK (unsupported for releases)",
                self.path,
                PINNED_SDK_VERSION,
                self.failures.join("; ")
            ),
        })
    }
}

/// Compare one candidate's facts against its pin. Returns every mismatch, not just the first, so
/// one log line explains what to replace.
pub fn check_facts(
    expected: &PinnedFile,
    expected_signer: &SignerSubject,
    facts: &ModuleFacts,
) -> Vec<String> {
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
    match &facts.signer {
        SignerStatus::Valid { subject } => {
            if !subject.matches(expected_signer) {
                failures.push(format!(
                    "signer mismatch (expected {expected_signer}, got {subject})"
                ));
            }
        }
        SignerStatus::Unsigned => {
            failures.push("unsigned: no Authenticode signature".to_owned());
        }
        SignerStatus::Invalid { code, message } => failures.push(format!(
            "invalid Authenticode signature (0x{code:08X}: {message})"
        )),
        SignerStatus::Unavailable { reason } => {
            failures.push(format!("Authenticode verification unavailable: {reason}"));
        }
        SignerStatus::Skipped { reason } => {
            failures.push(format!("signer not evaluated: {reason}"));
        }
    }
    failures
}

/// Check one existing candidate file against the embedded pin and the active policy.
///
/// The caller must only pass paths that resolved to a real file; a read/parse failure is returned
/// as `Err` so the loader can fail closed (or log, under `warn`).
pub fn check_candidate(
    spec: &'static DllSpec,
    path: &Path,
    policy: TrustPolicy,
) -> Result<TrustCheck, String> {
    let manifest = PinnedManifest::embedded()?;
    let expected = manifest.file_for_spec(spec)?.clone();
    let facts = collect_facts(path, &expected)?;
    let failures = check_facts(&expected, &manifest.signer, &facts);
    Ok(TrustCheck {
        spec_key: spec.key,
        path: path.display().to_string(),
        policy,
        expected,
        facts,
        failures,
    })
}

/// Hash + version + signer facts for `path`.
///
/// Authenticode is only evaluated when the size and SHA-256 already match the pin. A mismatched
/// file is rejected by the hash anyway; skipping the chain/signature code keeps a failed load
/// fast, offline and deterministic (the startup hang in 6777c58 was caused by a second
/// `WinVerifyTrust` attempt that was allowed to retrieve chain data from the network).
fn collect_facts(path: &Path, expected: &PinnedFile) -> Result<ModuleFacts, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| format!("cannot stat '{}': {error}", path.display()))?
        .len();
    let sha256 = hash_file(path)?;
    let file_version = read_file_version(path);
    let signer = if size == expected.bytes && sha256 == expected.sha256 {
        verify_authenticode(path)
    } else {
        SignerStatus::Skipped {
            reason: "size/SHA-256 did not match the pin; Authenticode not evaluated".to_owned(),
        }
    };
    Ok(ModuleFacts {
        size,
        sha256,
        file_version,
        signer,
    })
}

/// Stream one file through SHA-256 (the upscaler is 57 MB; do not read it into one buffer).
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
// Provider handle version pin
// ---------------------------------------------------------------------------------------------

/// The FFX API version an effect's provider handle must report for SDK 2.4.0.
pub fn expected_provider_version(spec_key: &str) -> Option<u32> {
    match spec_key {
        "upscaler" => Some(FFX_UPSCALER_VERSION),
        "denoiser" => Some(FFX_DENOISER_VERSION),
        "framegen" => Some(FFX_FRAMEGENERATION_VERSION),
        "radiancecache" => Some(FFX_RADIANCECACHE_VERSION),
        // The loader is not a provider: its version is the pinned file version only.
        _ => None,
    }
}

/// The low 32 bits of a provider id are the FFX API version (the high half is a provider hash;
/// e.g. `0xf5a5ca1e01001002` is upscaler 4.1.2). The whole id is not comparable across builds.
pub fn provider_version_matches(id: u64, expected: u32) -> bool {
    id as u32 == expected
}

/// The provider check's typed failure (or `None` when the policy downgrades it).
pub fn provider_version_error(
    spec_key: &'static str,
    expected: u32,
    observed: Option<u64>,
    policy: TrustPolicy,
) -> Option<crate::FfxError> {
    if policy != TrustPolicy::Enforce {
        return None;
    }
    let reason = match observed {
        Some(id) => format!(
            "provider version mismatch: expected FFX API 0x{expected:08X}, got id 0x{id:016x} \
             (low 32 bits 0x{:08X}); the loaded provider is not SDK {}",
            id as u32, PINNED_SDK_VERSION
        ),
        None => format!(
            "the provider handle did not report a version; cannot prove it is SDK {}",
            PINNED_SDK_VERSION
        ),
    };
    Some(crate::FfxError::Trust {
        dll: spec_key,
        reason,
    })
}

// ---------------------------------------------------------------------------------------------
// Java-visible status
// ---------------------------------------------------------------------------------------------

/// One line appended to `dx12GetFsr4Status` (no ABI symbol added). It is also written as evidence
/// when a module is loaded, so a missing line is itself diagnostic.
pub fn summary(policy: TrustPolicy, checks: &[&TrustCheck]) -> String {
    if policy == TrustPolicy::Off {
        return format!(
            "ffx trust: off (verification disabled; development only; SDK {PINNED_SDK_VERSION} \
             pin not enforced)"
        );
    }
    if checks.is_empty() {
        return format!(
            "ffx trust: {policy} (no FidelityFX module verified yet; SDK {PINNED_SDK_VERSION} pin)"
        );
    }
    if let Some(failed) = checks.iter().find(|check| !check.ok()) {
        return format!(
            "ffx trust: {policy} FAIL {}: {} (SDK {PINNED_SDK_VERSION} pin)",
            failed.spec_key,
            failed.failures.join("; ")
        );
    }
    let modules = checks
        .iter()
        .map(|check| check.status_segment())
        .collect::<Vec<_>>()
        .join(", ");
    format!("ffx trust: {policy} ok ({modules}; SDK {PINNED_SDK_VERSION} pin)")
}

// ---------------------------------------------------------------------------------------------
// Win32: version resource, Authenticode, signer certificate
// ---------------------------------------------------------------------------------------------

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Read `VS_FIXEDFILEINFO.dwFileVersion` (the four-part version Task Manager/PowerShell show).
pub fn read_file_version(path: &Path) -> Result<FileVersion, String> {
    use std::ffi::c_void;
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    use windows::core::PCWSTR;

    let name = wide(&path.to_string_lossy());
    let name = PCWSTR::from_raw(name.as_ptr());
    // SAFETY: `name` points at a live null-terminated UTF-16 path; no handle is requested.
    let size = unsafe { GetFileVersionInfoSizeW(name, None) };
    if size == 0 {
        return Err(
            "the PE has no version resource (GetFileVersionInfoSizeW returned 0)".to_owned(),
        );
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: `data` is `size` bytes of writable storage; the path is live.
    unsafe { GetFileVersionInfoW(name, None, size, data.as_mut_ptr() as *mut c_void) }
        .map_err(|error| format!("GetFileVersionInfoW failed: {error}"))?;

    let root = wide("\\");
    let mut block: *mut c_void = std::ptr::null_mut();
    let mut length = 0u32;
    // SAFETY: `data` is the version block just read; `root` is the null-terminated "\\" sub-block.
    let found = unsafe {
        VerQueryValueW(
            data.as_ptr() as *const c_void,
            PCWSTR::from_raw(root.as_ptr()),
            &mut block,
            &mut length,
        )
    };
    if !found.as_bool() || block.is_null() {
        return Err("VerQueryValueW(\\\\) returned no VS_FIXEDFILEINFO".to_owned());
    }
    if length < std::mem::size_of::<VS_FIXEDFILEINFO>() as u32 {
        return Err(format!(
            "the version block is {length} bytes, shorter than VS_FIXEDFILEINFO"
        ));
    }
    // SAFETY: `block` points at a VS_FIXEDFILEINFO of at least `length` bytes inside `data`.
    let info = unsafe { &*(block as *const VS_FIXEDFILEINFO) };
    if info.dwSignature != 0xFEEF_04BD {
        return Err(format!(
            "the version block signature is 0x{:08X}, not VS_FIXEDFILEINFO",
            info.dwSignature
        ));
    }
    Ok(FileVersion {
        major: (info.dwFileVersionMS >> 16) as u16,
        minor: (info.dwFileVersionMS & 0xFFFF) as u16,
        build: (info.dwFileVersionLS >> 16) as u16,
        revision: (info.dwFileVersionLS & 0xFFFF) as u16,
    })
}

/// Hard wall-clock budget for the offline Authenticode check. The Windows call is a single
/// cache-only/revocation-free operation and normally returns in milliseconds; this is the
/// fail-closed backstop for a pathological certificate store or filesystem stall. Startup must
/// never block indefinitely on a trust check (the 6777c58 in-client regression).
pub const AUTHENTICODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The provider flags used for every `WinVerifyTrust` call.
///
/// * `WTD_CACHE_ONLY_URL_RETRIEVAL` — never fetch chain/certificate data from the network.
/// * `WTD_REVOCATION_CHECK_NONE` — never fetch CRL/OCSP revocation data.
/// * `WTD_DISABLE_MD2_MD4` — reject the obsolete weak digest algorithms.
///
/// The legacy `fdwRevocationChecks` field is independently set to `WTD_REVOKE_NONE`.
fn offline_provider_flags() -> windows::Win32::Security::WinTrust::WINTRUST_DATA_PROVIDER_FLAGS {
    use windows::Win32::Security::WinTrust::{
        WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_DISABLE_MD2_MD4, WTD_REVOCATION_CHECK_NONE,
    };
    WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE | WTD_DISABLE_MD2_MD4
}

/// The `WinVerifyTrust` input for one file. Kept at module scope so the offline-policy test can
/// assert the exact struct a real verification uses, without touching the filesystem.
struct TrustData {
    file: windows::Win32::Security::WinTrust::WINTRUST_FILE_INFO,
    data: windows::Win32::Security::WinTrust::WINTRUST_DATA,
}

fn build_trust_data(wide_path: &[u16]) -> TrustData {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::WinTrust::{
        WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOKE_NONE,
        WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTD_UICONTEXT_EXECUTE,
    };
    use windows::core::PCWSTR;

    let file = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR::from_raw(wide_path.as_ptr()),
        hFile: HANDLE::default(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    TrustData {
        file,
        data: WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            pPolicyCallbackData: std::ptr::null_mut(),
            pSIPClientData: std::ptr::null_mut(),
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: std::ptr::null_mut(),
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            hWVTStateData: HANDLE::default(),
            pwszURLReference: windows::core::PWSTR::null(),
            dwProvFlags: offline_provider_flags(),
            dwUIContext: WTD_UICONTEXT_EXECUTE,
            pSignatureSettings: std::ptr::null_mut(),
        },
    }
}

/// One verify + state-close pair. No retry exists anywhere in this path.
fn run_trust_data(trust: &mut TrustData) -> i32 {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Security::WinTrust::{
        WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WTD_STATEACTION_CLOSE, WinVerifyTrust,
    };

    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // The union must point at the file info inside the same `TrustData` value.
    trust.data.Anonymous.pFile = &mut trust.file;
    // SAFETY: `action` is the generic-verify GUID; `trust.data` is a fully initialised
    // WINTRUST_DATA whose pFile points at a live WINTRUST_FILE_INFO.
    let status = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut action,
            &mut trust.data as *mut WINTRUST_DATA as *mut c_void,
        )
    };
    trust.data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: same live structures; CLOSE releases the state created by VERIFY.
    unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut action,
            &mut trust.data as *mut WINTRUST_DATA as *mut c_void,
        );
    }
    status
}

/// Ask Windows for an Authenticode verdict with the offline-only policy and read the embedded
/// signer certificate's subject.
///
/// Exactly **one** `WinVerifyTrust` verify pass is made (plus its state-close call); there is no
/// online retry. The call runs on a short-lived worker so a pathological block cannot stop the
/// game's startup thread; a timeout is a fail-closed `Unavailable` result and the caller does not
/// load the module. The caller has already matched size/SHA-256/version before we get here.
pub fn verify_authenticode(path: &Path) -> SignerStatus {
    let worker_path = path.to_path_buf();
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("ffx-trust-auth".to_owned())
        .spawn(move || {
            let status = verify_authenticode_offline(&worker_path);
            let _ = sender.send(status);
        });
    match spawned {
        Ok(_) => match receiver.recv_timeout(AUTHENTICODE_TIMEOUT) {
            Ok(status) => status,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => SignerStatus::Unavailable {
                reason: format!(
                    "offline Authenticode check exceeded {} ms (cache-only, no revocation)",
                    AUTHENTICODE_TIMEOUT.as_millis()
                ),
            },
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => SignerStatus::Unavailable {
                reason: "offline Authenticode worker disconnected without a verdict".to_owned(),
            },
        },
        Err(error) => SignerStatus::Unavailable {
            reason: format!("could not start the offline Authenticode worker: {error}"),
        },
    }
}

/// The actual single-pass offline check (runs on the worker thread).
fn verify_authenticode_offline(path: &Path) -> SignerStatus {
    let wide_path = wide(&path.to_string_lossy());
    let mut trust = build_trust_data(&wide_path);
    let status = run_trust_data(&mut trust);
    if status == 0 {
        return match read_signer_subject(&wide_path) {
            Ok(subject) => SignerStatus::Valid { subject },
            Err(error) => SignerStatus::Invalid {
                code: 0x800B_0003,
                message: format!(
                    "signature valid but the signer certificate is unreadable: {error}"
                ),
            },
        };
    }
    if status as u32 == 0x800B_0100 {
        return SignerStatus::Unsigned;
    }
    SignerStatus::Invalid {
        code: status as u32,
        message: trust_status_text(status),
    }
}

/// Extract the first signer certificate's subject from the file's PKCS#7 signature.
fn read_signer_subject(wide_path: &[u16]) -> Result<SignerSubject, String> {
    use std::ffi::c_void;
    use windows::Win32::Security::Cryptography::{
        CERT_CONTEXT, CERT_FIND_SUBJECT_CERT, CERT_INFO, CERT_NAME_RDN_TYPE,
        CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED, CERT_QUERY_CONTENT_TYPE,
        CERT_QUERY_ENCODING_TYPE, CERT_QUERY_FORMAT_FLAG_BINARY, CERT_QUERY_FORMAT_TYPE,
        CERT_QUERY_OBJECT_FILE, CERT_STRING_TYPE, CERT_X500_NAME_STR, CMSG_SIGNER_INFO,
        CMSG_SIGNER_INFO_PARAM, CertCloseStore, CertFindCertificateInStore,
        CertFreeCertificateContext, CertGetNameStringW, CryptMsgClose, CryptMsgGetParam,
        CryptQueryObject, HCERTSTORE,
    };
    struct Handles {
        store: HCERTSTORE,
        message: *const c_void,
        certificate: *const CERT_CONTEXT,
    }
    impl Drop for Handles {
        fn drop(&mut self) {
            // SAFETY: each handle was returned by the matching Crypt32 constructor and is closed
            // exactly once here; null handles are skipped.
            unsafe {
                if !self.certificate.is_null() {
                    let _ = CertFreeCertificateContext(Some(self.certificate));
                }
                if !self.message.is_null() {
                    let _ = CryptMsgClose(Some(self.message));
                }
                if !self.store.0.is_null() {
                    let _ = CertCloseStore(Some(self.store), 0);
                }
            }
        }
    }

    let mut encoding = CERT_QUERY_ENCODING_TYPE(0);
    let mut content = CERT_QUERY_CONTENT_TYPE(0);
    let mut format = CERT_QUERY_FORMAT_TYPE(0);
    let mut store = HCERTSTORE::default();
    let mut message: *mut c_void = std::ptr::null_mut();
    // SAFETY: the path is a live null-terminated UTF-16 string; all out-pointers are live.
    unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            wide_path.as_ptr() as *const c_void,
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            Some(&mut encoding),
            Some(&mut content),
            Some(&mut format),
            Some(&mut store),
            Some(&mut message),
            None,
        )
    }
    .map_err(|error| {
        format!(
            "CryptQueryObject failed (0x{:08X}): {error}",
            error.code().0
        )
    })?;

    let mut handles = Handles {
        store,
        message: message as *const c_void,
        certificate: std::ptr::null(),
    };

    let mut size = 0u32;
    // SAFETY: `message` is the live PKCS#7 handle from CryptQueryObject; a size query passes null.
    unsafe { CryptMsgGetParam(message, CMSG_SIGNER_INFO_PARAM, 0, None, &mut size) }
        .map_err(|error| format!("CryptMsgGetParam(size) failed: {error}"))?;
    if size == 0 {
        return Err("the signature has no CMSG_SIGNER_INFO".to_owned());
    }
    // Align the buffer for CMSG_SIGNER_INFO: Vec<u8> is only 1-byte aligned.
    let words = (size as usize).div_ceil(std::mem::size_of::<usize>());
    let mut buffer = vec![0usize; words];
    // SAFETY: the buffer is at least `size` bytes and usize-aligned; `message` is live.
    unsafe {
        CryptMsgGetParam(
            message,
            CMSG_SIGNER_INFO_PARAM,
            0,
            Some(buffer.as_mut_ptr() as *mut c_void),
            &mut size,
        )
    }
    .map_err(|error| format!("CryptMsgGetParam(data) failed: {error}"))?;
    // SAFETY: CryptMsgGetParam filled a CMSG_SIGNER_INFO at the (usize-aligned) buffer start.
    let signer = unsafe { &*(buffer.as_ptr() as *const CMSG_SIGNER_INFO) };
    if signer.Issuer.cbData == 0 || signer.SerialNumber.cbData == 0 {
        return Err("the signer info has no issuer/serial number".to_owned());
    }

    let cert_info = CERT_INFO {
        Issuer: signer.Issuer,
        SerialNumber: signer.SerialNumber,
        ..Default::default()
    };
    // SAFETY: `store` is the live certificate store from CryptQueryObject; `cert_info` carries
    // the issuer/serial pair copied from the signer info.
    let certificate = unsafe {
        CertFindCertificateInStore(
            store,
            encoding,
            0,
            CERT_FIND_SUBJECT_CERT,
            Some(&cert_info as *const CERT_INFO as *const c_void),
            None,
        )
    };
    if certificate.is_null() {
        return Err("CertFindCertificateInStore could not resolve the signer".to_owned());
    }
    // The store owns its own copy; the returned context is ours to free (the guard does it).
    handles.certificate = certificate;

    let mut name = vec![0u16; 512];
    // `CERT_NAME_RDN_TYPE` takes a *pointer* to a CERT_STRING_TYPE value (not the value cast to a
    // pointer): passing `CERT_OID_NAME_STR.0 as *const c_void` dereferences address 2 and AVs.
    let string_type: CERT_STRING_TYPE = CERT_X500_NAME_STR;
    let mut length = {
        // SAFETY: `certificate` is a live CERT_CONTEXT; `name` is a writable UTF-16 buffer.
        unsafe {
            CertGetNameStringW(
                certificate,
                CERT_NAME_RDN_TYPE,
                0,
                Some(&string_type as *const CERT_STRING_TYPE as *const c_void),
                Some(&mut name),
            )
        }
    };
    if length == 0 {
        return Err("CertGetNameStringW returned no subject".to_owned());
    }
    if length as usize > name.len() {
        name.resize(length as usize, 0);
        // SAFETY: `certificate` is live; the resized buffer holds `length` UTF-16 units.
        length = unsafe {
            CertGetNameStringW(
                certificate,
                CERT_NAME_RDN_TYPE,
                0,
                Some(&string_type as *const CERT_STRING_TYPE as *const c_void),
                Some(&mut name),
            )
        };
        if length == 0 || length as usize > name.len() {
            return Err("CertGetNameStringW overflowed its buffer".to_owned());
        }
    }
    let units = &name[..length as usize - 1];
    let text = String::from_utf16_lossy(units);
    SignerSubject::parse(&text)
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::{DENOISER_DLL, FRAMEGEN_DLL, LOADER_DLL, RADIANCECACHE_DLL, UPSCALER_DLL};

    fn embedded() -> &'static PinnedManifest {
        PinnedManifest::embedded().expect("the embedded canonical manifest must parse")
    }

    fn facts_for(file: &PinnedFile, signer: &SignerSubject) -> ModuleFacts {
        ModuleFacts {
            size: file.bytes,
            sha256: file.sha256,
            file_version: Ok(file.version),
            signer: SignerStatus::Valid {
                subject: signer.clone(),
            },
        }
    }

    fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("redstone-ffx-trust-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("candidate.bin");
        std::fs::write(&path, bytes).expect("write temp candidate");
        path
    }

    #[test]
    fn the_embedded_manifest_pins_sdk_2_4_0_and_all_five_binaries() {
        let manifest = embedded();
        assert_eq!(manifest.schema, PINNED_SCHEMA);
        assert_eq!(manifest.sdk_version, PINNED_SDK_VERSION);
        assert_eq!(manifest.signer.get("CN"), Some("Advanced Micro Devices"));
        assert_eq!(manifest.signer.get("O"), Some("Advanced Micro Devices"));
        assert_eq!(manifest.signer.get("C"), Some("US"));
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
    fn the_signer_policy_compares_attributes_not_formatting() {
        let pinned = SignerSubject::parse(
            "CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US",
        )
        .unwrap();
        let same = SignerSubject::parse(
            "C=US, s=California, o=Advanced Micro Devices, cn=Advanced Micro Devices",
        )
        .unwrap();
        assert!(same.matches(&pinned));
        let with_extra = SignerSubject::parse(
            "CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US, L=Sunnyvale",
        )
        .unwrap();
        assert!(with_extra.matches(&pinned));

        let wrong = SignerSubject::parse(
            "CN=Advanced Micro Devices Inc, O=Advanced Micro Devices, S=California, C=US",
        )
        .unwrap();
        assert!(!wrong.matches(&pinned));
        let missing_country = SignerSubject::parse(
            "CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California",
        )
        .unwrap();
        assert!(!missing_country.matches(&pinned));
        assert!(SignerSubject::parse("").is_err());
        assert!(SignerSubject::parse("not-a-pair").is_err());
    }

    #[test]
    fn the_policy_fails_closed_by_default_and_on_garbage() {
        assert_eq!(TrustPolicy::resolve(None), TrustPolicy::Enforce);
        assert_eq!(TrustPolicy::resolve(Some("")), TrustPolicy::Enforce);
        assert_eq!(TrustPolicy::resolve(Some("enforce")), TrustPolicy::Enforce);
        assert_eq!(TrustPolicy::resolve(Some("WARN")), TrustPolicy::Warn);
        assert_eq!(TrustPolicy::resolve(Some(" off ")), TrustPolicy::Off);
        assert_eq!(TrustPolicy::resolve(Some("skip")), TrustPolicy::Enforce);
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
        let good = facts_for(file, &manifest.signer);
        assert!(check_facts(file, &manifest.signer, &good).is_empty());

        let mut wrong = good.clone();
        wrong.size += 1;
        wrong.sha256[0] ^= 0xFF;
        wrong.file_version = Ok(FileVersion::from_str("4.1.2.4000").unwrap());
        wrong.signer = SignerStatus::Valid {
            subject: SignerSubject::parse("CN=Not AMD, O=Not AMD, C=US").unwrap(),
        };
        let failures = check_facts(file, &manifest.signer, &wrong);
        assert_eq!(failures.len(), 4, "{failures:?}");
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
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("signer mismatch"))
        );
    }

    #[test]
    fn mixed_sdk_and_unsigned_files_are_rejected() {
        let manifest = embedded();
        let upscaler = manifest
            .file_for_name("amd_fidelityfx_upscaler_dx12.dll")
            .unwrap();
        let denoiser = manifest
            .file_for_name("amd_fidelityfx_denoiser_dx12.dll")
            .unwrap();

        // A 1.2.1 provider from another SDK build is a version mismatch, even if a caller somehow
        // got a matching hash past the loader.
        let mut mixed = facts_for(denoiser, &manifest.signer);
        mixed.file_version = Ok(FileVersion::from_str("1.2.1.4000").unwrap());
        let failures = check_facts(denoiser, &manifest.signer, &mixed);
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("mixed SDK files are rejected")),
            "{failures:?}"
        );

        // An unsigned file is never accepted by the signer policy.
        let mut unsigned = facts_for(upscaler, &manifest.signer);
        unsigned.signer = SignerStatus::Unsigned;
        assert!(
            check_facts(upscaler, &manifest.signer, &unsigned)
                .iter()
                .any(|failure| failure.contains("unsigned"))
        );

        // An unavailable Authenticode API fails closed too (the hash pin is the fallback only when
        // the file matches; a caller that cannot prove the signer is not trusted).
        let mut unavailable = facts_for(upscaler, &manifest.signer);
        unavailable.signer = SignerStatus::Unavailable {
            reason: "wintrust.dll missing".to_owned(),
        };
        assert!(
            check_facts(upscaler, &manifest.signer, &unavailable)
                .iter()
                .any(|failure| failure.contains("Authenticode"))
        );
    }

    #[test]
    fn check_candidate_hashes_the_actual_file_and_rejects_a_text_file() {
        let path = temp_file("text", b"this is not an AMD DLL");
        let started = std::time::Instant::now();
        let check = check_candidate(&UPSCALER_DLL, &path, TrustPolicy::Enforce).unwrap();
        // A hash/version mismatch short-circuits before WinVerifyTrust; this must stay a file
        // read, not a chain/network/certificate operation.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "a rejected file must not reach the Authenticode phase: {:?}",
            started.elapsed()
        );
        assert!(!check.ok());
        assert_eq!(check.facts.size, b"this is not an AMD DLL".len() as u64);
        assert!(
            matches!(check.facts.signer, SignerStatus::Skipped { .. }),
            "{:?}",
            check.facts.signer
        );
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
        assert!(
            check
                .failures
                .iter()
                .any(|failure| failure.contains("signer not evaluated")),
            "{:?}",
            check.failures
        );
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
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_authenticode_policy_is_offline_and_single_pass() {
        use std::time::Duration;
        use windows::Win32::Security::WinTrust::{
            WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_DISABLE_MD2_MD4, WTD_REVOCATION_CHECK_CHAIN,
            WTD_REVOCATION_CHECK_END_CERT, WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE, WTD_UI_NONE,
        };

        let flags = offline_provider_flags();
        assert!(
            flags.contains(WTD_CACHE_ONLY_URL_RETRIEVAL),
            "chain retrieval must be cache-only"
        );
        assert!(
            flags.contains(WTD_REVOCATION_CHECK_NONE),
            "revocation checks must be disabled"
        );
        assert!(flags.contains(WTD_DISABLE_MD2_MD4));
        assert!(
            !flags.contains(WTD_REVOCATION_CHECK_CHAIN)
                && !flags.contains(WTD_REVOCATION_CHECK_END_CERT),
            "no CRL/OCSP chain check may be requested"
        );
        assert_eq!(WTD_REVOKE_NONE.0, 0);
        assert_eq!(WTD_UI_NONE.0, 2);
        // The wall-clock backstop is generous enough for a 57 MB upscaler on a cold disk and
        // still far below the OS network timeout that caused the in-client startup hang.
        assert!(
            AUTHENTICODE_TIMEOUT >= Duration::from_secs(1)
                && AUTHENTICODE_TIMEOUT <= Duration::from_secs(10)
        );

        // The struct actually handed to WinVerifyTrust must carry the same policy and the legacy
        // revocation field must be none too (some providers look at either field).
        let wide_path = wide("C:\\does-not-exist.dll");
        let trust = build_trust_data(&wide_path);
        assert_eq!(trust.data.dwProvFlags, flags);
        assert_eq!(trust.data.fdwRevocationChecks, WTD_REVOKE_NONE);
        assert_eq!(trust.data.dwUIChoice, WTD_UI_NONE);
        assert_eq!(
            trust.data.dwStateAction,
            windows::Win32::Security::WinTrust::WTD_STATEACTION_VERIFY
        );
        assert_eq!(
            trust.file.cbStruct,
            std::mem::size_of::<windows::Win32::Security::WinTrust::WINTRUST_FILE_INFO>() as u32
        );
        assert_eq!(
            trust.data.cbStruct,
            std::mem::size_of::<windows::Win32::Security::WinTrust::WINTRUST_DATA>() as u32
        );
    }

    #[test]
    fn provider_ids_are_compared_on_their_ffx_api_low_word() {
        assert!(provider_version_matches(
            0xf5a5_ca1e_0100_1002,
            FFX_UPSCALER_VERSION
        ));
        assert!(!provider_version_matches(
            0xf5a5_ca1e_00c0_1006,
            FFX_UPSCALER_VERSION
        ));
        assert!(provider_version_matches(
            0xf600_0000_0100_0002,
            FFX_FRAMEGENERATION_VERSION
        ));
        assert!(provider_version_matches(
            0x7456_0001_0040_2001,
            FFX_DENOISER_VERSION
        ));
        assert!(provider_version_matches(
            0xaad1_a2ce_0000_9000,
            FFX_RADIANCECACHE_VERSION
        ));
        assert_eq!(expected_provider_version("loader"), None);
        assert_eq!(
            expected_provider_version("upscaler"),
            Some(FFX_UPSCALER_VERSION)
        );
        assert!(
            provider_version_error("upscaler", FFX_UPSCALER_VERSION, None, TrustPolicy::Enforce)
                .is_some()
        );
        assert!(
            provider_version_error("upscaler", FFX_UPSCALER_VERSION, None, TrustPolicy::Warn)
                .is_none()
        );
    }

    #[test]
    fn the_status_summary_is_one_line_and_names_the_reason() {
        let manifest = embedded();
        let file = manifest.file_for_name("amd_fidelityfx_dx12.dll").unwrap();
        let check = TrustCheck {
            spec_key: LOADER_DLL.key,
            path: "C:\\game\\dx12mod\\amd_fidelityfx_dx12.dll".to_owned(),
            policy: TrustPolicy::Enforce,
            expected: file.clone(),
            facts: facts_for(file, &manifest.signer),
            failures: Vec::new(),
        };
        let line = summary(TrustPolicy::Enforce, &[&check]);
        assert!(line.starts_with("ffx trust: enforce ok"), "{line}");
        assert!(line.contains("loader=2.3.0.4555 ok"), "{line}");
        assert!(!line.contains('\n'), "{line}");

        let mut failed = check.clone();
        failed.failures = vec!["sha256 mismatch".to_owned()];
        let line = summary(TrustPolicy::Enforce, &[&failed]);
        assert!(line.contains("FAIL loader"), "{line}");
        assert!(line.contains("sha256 mismatch"), "{line}");
        assert!(summary(TrustPolicy::Warn, &[]).contains("no FidelityFX module verified"));
        assert!(summary(TrustPolicy::Off, &[]).contains("ffx trust: off"));
    }

    /// Opt-in end-to-end check against the real installed SDK 2.4.0 files (no GPU/client needed):
    ///
    /// ```text
    /// DX12_FFX_TRUST_TEST_DIR=<instance>\dx12mod \
    ///   cargo test -p redstone-ffx --lib trust::tests::the_real_bundle -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "set DX12_FFX_TRUST_TEST_DIR to a directory with the five signed AMD DLLs"]
    fn the_real_bundle_matches_the_pinned_manifest_and_amd_signer() {
        let dir = std::env::var("DX12_FFX_TRUST_TEST_DIR")
            .expect("set DX12_FFX_TRUST_TEST_DIR to the dx12mod directory");
        let manifest = embedded();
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
            match &check.facts.signer {
                SignerStatus::Valid { subject } => assert!(
                    subject.matches(&manifest.signer),
                    "{} signer {subject}",
                    path.display()
                ),
                other => panic!("{} signer: {other}", path.display()),
            }
        }
    }
}
