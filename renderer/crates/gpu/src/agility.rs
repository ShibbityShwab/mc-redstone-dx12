//! Opt-in probe for the D3D12 Independent Devices API (Agility SDK selection from inside
//! `javaw.exe`).
//!
//! **This module is deliberately not used by [`crate::device::Device::create`] or any product
//! path.** It exists so `dx12host --probe-agility` can answer one open question with evidence:
//! can a DLL/plugin in a process whose main executable does not export the Agility SDK
//! symbols load a side-by-side `D3D12Core.dll` and create a device on it?
//!
//! The documented route is the Independent Devices API:
//!
//! 1. `D3D12GetInterface(CLSID_D3D12SDKConfiguration) -> ID3D12SDKConfiguration1`
//! 2. `ID3D12SDKConfiguration1::CreateDeviceFactory(sdk_version, sdk_path) -> ID3D12DeviceFactory`
//! 3. `ID3D12DeviceFactory::CreateDevice(adapter, FL 12_2) -> ID3D12Device`
//!
//! The Microsoft D3D12 Independent Devices spec states that `CreateDeviceFactory` "does not
//! require developer mode" and accepts a path to a side-by-side `D3D12Core.dll`; the path is not
//! required to be relative to the `.exe` (the older `ID3D12SDKConfiguration::SetSDKVersion`
//! does require developer mode and an exe-relative path). See
//! `docs/DX12-ULTIMATE-ROADMAP-2026-12-14.md` §3 for the sources and caveats.
//!
//! Inputs (environment, because `dx12host` takes one command):
//!   * `DX12_AGILITY_SDK_VERSION` — e.g. `621` (must match the DLL's `D3D12SDKVersion`)
//!   * `DX12_AGILITY_SDK_PATH`    — directory containing `D3D12Core.dll`
//!
//! The probe creates no queue, no command list and no GPU work. It only creates one device and
//! calls `CheckFeatureSupport`. Running it requires the factory GPU lease.

#![allow(unsafe_code)] // D3D12GetInterface / CheckFeatureSupport; every unsafe block is documented.

use std::mem::size_of;
use std::path::PathBuf;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_2;
use windows::Win32::Graphics::Direct3D12::{
    CLSID_D3D12SDKConfiguration, D3D_HIGHEST_SHADER_MODEL, D3D12_FEATURE_D3D12_OPTIONS5,
    D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_D3D12_OPTIONS21,
    D3D12_FEATURE_DATA_D3D12_OPTIONS5, D3D12_FEATURE_DATA_D3D12_OPTIONS12,
    D3D12_FEATURE_DATA_D3D12_OPTIONS21, D3D12_FEATURE_DATA_SHADER_MODEL,
    D3D12_FEATURE_SHADER_MODEL, D3D12GetInterface, ID3D12Device, ID3D12DeviceFactory,
    ID3D12SDKConfiguration1,
};
use windows::core::{IUnknown, Interface, PCSTR};

use crate::adapter::{AdapterList, AdapterSelection};
use crate::caps::{Options12, Options21};

/// Environment variable naming the Agility SDK version (the DLL's `D3D12SDKVersion`).
pub const AGILITY_VERSION_ENV: &str = "DX12_AGILITY_SDK_VERSION";
/// Environment variable naming the directory that contains `D3D12Core.dll`.
pub const AGILITY_PATH_ENV: &str = "DX12_AGILITY_SDK_PATH";
/// Product opt-in switch: `DX12_AGILITY_SDK=1` asks [`crate::device::Device::create`] to
/// create its device through the Independent Devices factory. Unset/0 keeps the OS runtime.
pub const AGILITY_ENABLE_ENV: &str = "DX12_AGILITY_SDK";

/// Parse the opt-in switch value (`1`, `true`, `on`, `yes` → `true`; anything else → `false`).
pub fn parse_enable_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

/// True when the product should try the side-by-side Agility runtime. Default: **off**.
pub fn requested_from_env() -> bool {
    std::env::var(AGILITY_ENABLE_ENV).is_ok_and(|value| parse_enable_flag(&value))
}

/// Resolve the SDK inputs from the environment and create the Independent Devices factory:
/// `D3D12GetInterface(CLSID_D3D12SDKConfiguration)` → `ID3D12SDKConfiguration1` →
/// `CreateDeviceFactory(sdk_version, sdk_path)` → `ID3D12DeviceFactory`.
///
/// This performs no device creation. Both the opt-in renderer path
/// ([`crate::device::Device::create`]) and [`probe_independent_device`] call it, so the probe
/// exercises the same factory setup the product would use.
pub fn create_device_factory(config: &AgilityProbeConfig) -> Result<ID3D12DeviceFactory, String> {
    let _directory = config.validate()?;
    let path_bytes = config
        .sdk_path
        .as_bytes()
        .iter()
        .copied()
        .chain(std::iter::once(0))
        .collect::<Vec<u8>>();

    // 1. D3D12GetInterface(CLSID_D3D12SDKConfiguration, IID_ID3D12SDKConfiguration1).
    let mut sdk_configuration: Option<ID3D12SDKConfiguration1> = None;
    // SAFETY: `CLSID_D3D12SDKConfiguration` is a valid GUID and `sdk_configuration` is a live
    // out-pointer to `Option<ID3D12SDKConfiguration1>` for the duration of the call.
    if let Err(error) =
        unsafe { D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk_configuration) }
    {
        return Err(format!(
            "D3D12GetInterface(CLSID_D3D12SDKConfiguration) failed: {error}"
        ));
    }
    let sdk_configuration = sdk_configuration.ok_or_else(|| {
        "D3D12GetInterface succeeded but returned no ID3D12SDKConfiguration1".to_owned()
    })?;

    // 2. CreateDeviceFactory(sdk_version, sdk_path) -> ID3D12DeviceFactory.
    // SAFETY: the path is a NUL-terminated byte string that lives for the whole call; the
    // version is the caller's validated D3D12SDKVersion. The vtable belongs to the interface
    // returned by step 1.
    unsafe {
        sdk_configuration
            .CreateDeviceFactory(config.sdk_version, PCSTR::from_raw(path_bytes.as_ptr()))
    }
    .map_err(|error| {
        format!(
            "ID3D12SDKConfiguration1::CreateDeviceFactory(version={}, path={:?}) failed: {error}",
            config.sdk_version, config.sdk_path
        )
    })
}

/// Validated probe inputs: `sdk_version` + the directory with the side-by-side `D3D12Core.dll`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgilityProbeConfig {
    /// `D3D12SDKVersion` exported by the target `D3D12Core.dll` (e.g. `621` for Agility 1.621).
    pub sdk_version: u32,
    /// Directory that contains `D3D12Core.dll` (passed verbatim to the runtime).
    pub sdk_path: String,
}

impl AgilityProbeConfig {
    /// Parse `version` and `path` strings without touching the filesystem or environment.
    pub fn parse(version: &str, path: &str) -> Result<Self, String> {
        let trimmed_version = version.trim();
        let sdk_version: u32 = trimmed_version.parse().map_err(|_| {
            format!(
                "{AGILITY_VERSION_ENV} must be a positive integer such as 621, got {trimmed_version:?}"
            )
        })?;
        if sdk_version == 0 || sdk_version > 9999 {
            return Err(format!(
                "{AGILITY_VERSION_ENV}={sdk_version} is outside the D3D12SDKVersion range"
            ));
        }
        let trimmed_path = path.trim();
        if trimmed_path.is_empty() {
            return Err(format!("{AGILITY_PATH_ENV} is empty"));
        }
        Ok(Self {
            sdk_version,
            sdk_path: trimmed_path.to_owned(),
        })
    }

    /// Read both inputs from the process environment.
    pub fn from_env() -> Result<Self, String> {
        let version = std::env::var(AGILITY_VERSION_ENV).map_err(|_| {
            format!("{AGILITY_VERSION_ENV} is not set (example: 621 for Agility SDK 1.621.0)")
        })?;
        let path = std::env::var(AGILITY_PATH_ENV).map_err(|_| {
            format!("{AGILITY_PATH_ENV} is not set (directory containing D3D12Core.dll)")
        })?;
        Self::parse(&version, &path)
    }

    /// Check that the directory exists and contains `D3D12Core.dll`. Returns the directory.
    pub fn validate(&self) -> Result<PathBuf, String> {
        let directory = PathBuf::from(&self.sdk_path);
        if !directory.is_dir() {
            return Err(format!(
                "{AGILITY_PATH_ENV}={:?} is not a directory",
                self.sdk_path
            ));
        }
        let core = directory.join("D3D12Core.dll");
        if !core.is_file() {
            return Err(format!(
                "no D3D12Core.dll in {directory:?} (expected the Agility SDK runtime payload)"
            ));
        }
        Ok(directory)
    }
}

/// Everything the probe observed, formatted for stdout and one evidence line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgilityProbeReport {
    /// Requested `D3D12SDKVersion`.
    pub sdk_version: u32,
    /// Directory passed to `CreateDeviceFactory`.
    pub sdk_path: String,
    /// Adapter name the independent device was created on.
    pub adapter: String,
    /// Highest shader model reported by the **independent device** (e.g. `"6.9"`), or
    /// `"unsupported"` if `CheckFeatureSupport(SHADER_MODEL)` failed.
    pub shader_model: String,
    /// Ray-tracing tier reported by the independent device (`"1.1"`, `"1.2"`, ...).
    pub raytracing_tier: String,
    /// `OPTIONS12` summary from the independent device (`unsupported` when the query fails).
    pub options12: String,
    /// `OPTIONS21` summary (work graphs + execute indirect) from the independent device.
    pub options21: String,
    /// One-line greppable evidence record.
    pub evidence_line: String,
}

/// Run the Independent Devices probe: `D3D12GetInterface` -> `CreateDeviceFactory` ->
/// `CreateDevice` -> read caps. **GPU lease required** (creates a device; no GPU work).
///
/// Every step reports its HRESULT in the error string. The created device, factory and SDK
/// configuration interface are dropped before returning (the loaded `D3D12Core.dll` stays in the
/// process until exit; that is fine for a one-shot probe).
pub fn probe_independent_device(config: &AgilityProbeConfig) -> Result<AgilityProbeReport, String> {
    let directory = config.validate()?;
    // Steps 1–2 (the factory setup) are shared with the opt-in renderer path.
    let factory = create_device_factory(config)?;

    // 3. Pick the same adapter policy the product uses (`AdapterSelection::Auto`) and create a
    //    device on the side-by-side runtime.
    let adapters =
        AdapterList::enumerate().map_err(|error| format!("adapter enumeration: {error}"))?;
    let entry = adapters
        .select(AdapterSelection::Auto)
        .map_err(|error| format!("adapter selection: {error}"))?;
    let adapter_name = entry.info().name.clone();
    let adapter_unknown: IUnknown = entry
        .adapter()
        .cast()
        .map_err(|error| format!("IDXGIAdapter1 -> IUnknown cast failed: {error}"))?;
    let mut device_slot: Option<ID3D12Device> = None;
    // SAFETY: `adapter_unknown` is the DXGI adapter the factory's CreateDevice expects and
    // `device_slot` is a live out-pointer for the duration of the call.
    if let Err(error) =
        unsafe { factory.CreateDevice(&adapter_unknown, D3D_FEATURE_LEVEL_12_2, &mut device_slot) }
    {
        return Err(format!(
            "ID3D12DeviceFactory::CreateDevice(FL 12_2) failed on the {adapter_name:?} adapter: {error}"
        ));
    }
    let device = device_slot.ok_or_else(|| {
        "ID3D12DeviceFactory::CreateDevice succeeded but returned no ID3D12Device".to_owned()
    })?;

    // 4. Read the capability blocks that decide what the newer runtime would unlock.
    let shader_model = query_shader_model(&device);
    let raytracing_tier = query_raytracing_tier(&device);
    let options12 = query_options12(&device);
    let options21 = query_options21(&device);

    let evidence_line = format!(
        "[dx12-agility-probe] sdk={} path={:?} getInterface=ok sdkConfiguration1=yes \
         createDeviceFactory=ok createDevice=ok adapter={:?} sm={} dxr={} {} {} \
         queue=none gpuWork=0",
        config.sdk_version,
        directory.display(),
        adapter_name,
        shader_model,
        raytracing_tier,
        options12,
        options21,
    );
    let _ = redstone_diag::evidence(&evidence_line);

    Ok(AgilityProbeReport {
        sdk_version: config.sdk_version,
        sdk_path: config.sdk_path.clone(),
        adapter: adapter_name,
        shader_model,
        raytracing_tier,
        options12,
        options21,
        evidence_line,
    })
}

fn query_shader_model(device: &ID3D12Device) -> String {
    let mut data = D3D12_FEATURE_DATA_SHADER_MODEL {
        HighestShaderModel: D3D_HIGHEST_SHADER_MODEL,
    };
    // SAFETY: `data` is a correctly sized, writable feature struct and `device` is live.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_SHADER_MODEL,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32,
        )
    } {
        Ok(()) => {
            let raw = data.HighestShaderModel.0.max(0) as u32;
            format!("{}.{}", raw >> 4, raw & 0xF)
        }
        Err(_) => "unsupported".to_owned(),
    }
}

fn query_raytracing_tier(device: &ID3D12Device) -> String {
    let mut data = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: `data` is a correctly sized, writable feature struct and `device` is live.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32,
        )
    } {
        Ok(()) => format!(
            "{}.{}",
            data.RaytracingTier.0 / 10,
            data.RaytracingTier.0 % 10
        ),
        Err(_) => "unsupported".to_owned(),
    }
}

fn query_options12(device: &ID3D12Device) -> String {
    let mut data = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: `data` is a correctly sized, writable feature struct and `device` is live.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS12,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
        )
    } {
        Ok(()) => {
            let options = Options12 {
                enhanced_barriers: data.EnhancedBarriersSupported.as_bool(),
                relaxed_format_casting: data.RelaxedFormatCastingSupported.as_bool(),
                ms_primitives_include_culled: crate::caps::TriState::from_raw(
                    data.MSPrimitivesPipelineStatisticIncludesCulledPrimitives.0,
                ),
            };
            format!(
                "options12=yes enhancedBarriers={} relaxedFormatCasting={}",
                options.enhanced_barriers_text(),
                if options.relaxed_format_casting {
                    "yes"
                } else {
                    "no"
                }
            )
        }
        Err(_) => "options12=unsupported".to_owned(),
    }
}

fn query_options21(device: &ID3D12Device) -> String {
    let mut data = D3D12_FEATURE_DATA_D3D12_OPTIONS21::default();
    // SAFETY: `data` is a correctly sized, writable feature struct and `device` is live.
    match unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS21,
            std::ptr::addr_of_mut!(data).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS21>() as u32,
        )
    } {
        Ok(()) => {
            let options = Options21 {
                work_graphs_tier: data.WorkGraphsTier.0,
                execute_indirect_tier: data.ExecuteIndirectTier.0,
                sample_cmp_gradient_and_bias: data.SampleCmpGradientAndBiasSupported.as_bool(),
                extended_command_info: data.ExtendedCommandInfoSupported.as_bool(),
            };
            format!(
                "workGraphs={} execIndirect={}",
                options.work_graphs_text(),
                options.execute_indirect_text()
            )
        }
        Err(_) => "workGraphs=unsupported execIndirect=unsupported".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_config_parses_version_and_path() {
        let config = AgilityProbeConfig::parse(" 621 ", " C:\\sdk\\D3D12 ").expect("valid config");
        assert_eq!(config.sdk_version, 621);
        assert_eq!(config.sdk_path, "C:\\sdk\\D3D12");
        assert!(AgilityProbeConfig::parse("", "C:\\sdk").is_err());
        assert!(AgilityProbeConfig::parse("not-a-number", "C:\\sdk").is_err());
        assert!(AgilityProbeConfig::parse("0", "C:\\sdk").is_err());
        assert!(AgilityProbeConfig::parse("621", "   ").is_err());
    }

    #[test]
    fn probe_config_validates_d3d12core_presence_without_a_device() {
        let dir = std::env::temp_dir().join(format!(
            "redstone-agility-probe-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let config = AgilityProbeConfig::parse("621", &dir.to_string_lossy()).expect("config");
        // Directory exists but D3D12Core.dll does not: refuse before any D3D12 call.
        assert!(
            config.validate().is_err(),
            "missing D3D12Core.dll must fail"
        );
        std::fs::write(dir.join("D3D12Core.dll"), b"not a real dll").expect("write marker");
        assert_eq!(config.validate().expect("marker passes validate"), dir);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn probe_config_rejects_a_missing_directory() {
        let dir = std::env::temp_dir().join(format!(
            "redstone-agility-probe-missing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let config = AgilityProbeConfig::parse("621", &dir.to_string_lossy()).expect("config");
        assert!(config.validate().is_err());
    }

    #[test]
    fn enable_flag_is_opt_in_only() {
        for value in ["1", "true", "ON", " yes "] {
            assert!(parse_enable_flag(value), "{value:?} should enable");
        }
        for value in ["", "0", "false", "off", "no", "enable"] {
            assert!(!parse_enable_flag(value), "{value:?} should not enable");
        }
    }
}
