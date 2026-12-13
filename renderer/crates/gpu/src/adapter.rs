//! DXGI factory and adapter enumeration (W2, oracle unit C12).
//!
//! The frozen oracle's `enumerateAdaptersJson` (`native/src/dx12_device.cpp:6132-6181`)
//! enumerates `IDXGIFactory4::EnumAdapters`, reads `DXGI_ADAPTER_DESC1`, and filters to
//! adapters that support D3D12 by creating a throw-away device per adapter. This module keeps
//! the same DXGI view but deliberately separates **enumeration** (CPU-only, used by
//! `dx12host --list-adapters`) from **device probing** (which creates a D3D12 device and is
//! part of `Device::create`/`--probe-device`, where the GPU lease applies).
//!
//! # Adapter policy
//!
//! The product target is an AMD RDNA4 GPU, but this layer must not hard-fail on another
//! vendor: the product gate belongs higher (the renderer can still create a device for
//! diagnostics and shader probes). Selection is therefore:
//!
//! 1. skip software adapters when a hardware adapter exists,
//! 2. prefer vendor `0x1002` (AMD),
//! 3. among AMD adapters prefer a name that identifies an RDNA4 board (`RX 9…`, `RDNA4`,
//!    `R9700`); DXGI exposes no architecture id, so this is an advisory name heuristic,
//! 4. break ties by dedicated VRAM and then by the lowest adapter index.
//!
//! `Device::create` logs the vendor either way and increments `gpu.adapter.non_amd` when the
//! selected adapter is not AMD.

#![allow(unsafe_code)] // DXGI COM calls; every `unsafe` block below has a safety comment.

use std::cmp::Reverse;
use std::fmt;

use redstone_diag::{Level, diag};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ERROR_NOT_FOUND, IDXGIAdapter1, IDXGIFactory4,
};

use crate::error::{GpuError, hr_code};

/// `DXGI_ADAPTER_FLAG_SOFTWARE` (`DXGI_ADAPTER_FLAG` is a `UINT` in the header).
const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;

/// PCI vendor id for AMD.
pub const AMD_VENDOR_ID: u32 = 0x1002;

/// A stable, copyable view of a `LUID` that can be formatted and rebuilt without a COM call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdapterLuid {
    /// `LUID::LowPart`.
    pub low_part: u32,
    /// `LUID::HighPart`.
    pub high_part: i32,
}

impl AdapterLuid {
    /// Format exactly like the oracle's settings-UI JSON (`"%08X%08X"`).
    pub fn text(&self) -> String {
        format!("{:08X}{:08X}", self.low_part, self.high_part as u32)
    }

    /// Rebuild the Win32 `LUID` for `IDXGIFactory4::EnumAdapterByLuid`.
    pub fn to_windows(self) -> LUID {
        LUID {
            LowPart: self.low_part,
            HighPart: self.high_part,
        }
    }
}

/// One DXGI adapter as reported by `DXGI_ADAPTER_DESC1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    /// Enumeration index passed to `EnumAdapters1`.
    pub index: u32,
    /// `Description`, UTF-16 lossily converted (DXGI names are not guaranteed valid UTF-8
    /// after the code-page conversion the oracle performed).
    pub name: String,
    /// `VendorId`.
    pub vendor_id: u32,
    /// `DeviceId`.
    pub device_id: u32,
    /// `SubSysId`.
    pub sub_sys_id: u32,
    /// `Revision`.
    pub revision: u32,
    /// `DedicatedVideoMemory` in bytes.
    pub dedicated_video_memory: u64,
    /// `DedicatedSystemMemory` in bytes.
    pub dedicated_system_memory: u64,
    /// `SharedSystemMemory` in bytes.
    pub shared_system_memory: u64,
    /// `AdapterLuid`.
    pub luid: AdapterLuid,
    /// Raw `DXGI_ADAPTER_DESC1::Flags`.
    pub flags: u32,
}

impl AdapterInfo {
    /// Build the summary from a Win32 descriptor.
    pub fn from_desc1(index: u32, desc: &DXGI_ADAPTER_DESC1) -> Self {
        let end = desc
            .Description
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(desc.Description.len());
        Self {
            index,
            name: String::from_utf16_lossy(&desc.Description[..end]),
            vendor_id: desc.VendorId,
            device_id: desc.DeviceId,
            sub_sys_id: desc.SubSysId,
            revision: desc.Revision,
            dedicated_video_memory: desc.DedicatedVideoMemory as u64,
            dedicated_system_memory: desc.DedicatedSystemMemory as u64,
            shared_system_memory: desc.SharedSystemMemory as u64,
            luid: AdapterLuid {
                low_part: desc.AdapterLuid.LowPart,
                high_part: desc.AdapterLuid.HighPart,
            },
            flags: desc.Flags,
        }
    }

    /// Whether this is an AMD adapter.
    pub fn is_amd(&self) -> bool {
        self.vendor_id == AMD_VENDOR_ID
    }

    /// Whether DXGI marks this as a software adapter (for example the Basic Render Driver).
    pub fn is_software(&self) -> bool {
        self.flags & DXGI_ADAPTER_FLAG_SOFTWARE != 0
    }

    /// Dedicated VRAM in MiB, the unit this crate reports.
    pub fn vram_mib(&self) -> u64 {
        self.dedicated_video_memory / (1024 * 1024)
    }

    /// Human-readable vendor label for logs. Unknown vendors stay numeric in [`summary`].
    ///
    /// [`summary`]: Self::summary
    pub fn vendor_label(&self) -> &'static str {
        match self.vendor_id {
            AMD_VENDOR_ID => "AMD",
            0x10DE => "NVIDIA",
            0x8086 => "Intel",
            0x1414 => "Microsoft",
            _ => "other",
        }
    }

    /// Advisory RDNA4 detection.
    ///
    /// DXGI has no architecture field. These substrings are the shipping RDNA4 marketing
    /// names/spellings; a false negative only loses the tie-break, never device creation.
    pub fn looks_like_rdna4(&self) -> bool {
        let name = self.name.to_ascii_uppercase();
        name.contains("RX 9")
            || name.contains("RDNA4")
            || name.contains("RDNA 4")
            || name.contains("R9700")
    }

    /// One-line adapter summary used by `dx12host --list-adapters` and the device log.
    pub fn summary(&self) -> String {
        format!(
            "adapter[{}] name=\"{}\" vendor={} vid=0x{:04X} did=0x{:04X} \
             vram={}MiB luid={} rdna4={} software={}",
            self.index,
            self.name,
            self.vendor_label(),
            self.vendor_id,
            self.device_id,
            self.vram_mib(),
            self.luid.text(),
            yes_no(self.looks_like_rdna4()),
            yes_no(self.is_software())
        )
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn preference_score(adapter: &AdapterInfo) -> i32 {
    // A software adapter is only selected when it is the only one left.
    if adapter.is_software() {
        return -1_000;
    }
    let mut score = 0;
    if adapter.is_amd() {
        score += 100;
    }
    if adapter.looks_like_rdna4() {
        score += 50;
    }
    score
}

/// Index of the adapter this policy prefers, or `None` for an empty list.
///
/// Pure CPU so the selection policy is unit-tested without touching DXGI.
pub fn preferred_adapter_index(adapters: &[AdapterInfo]) -> Option<usize> {
    adapters
        .iter()
        .enumerate()
        .max_by_key(|(index, adapter)| {
            (
                preference_score(adapter),
                adapter.dedicated_video_memory,
                Reverse(*index),
            )
        })
        .map(|(index, _)| index)
}

/// Which adapter `Device::create` should use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AdapterSelection {
    /// Apply [`preferred_adapter_index`].
    #[default]
    Auto,
    /// Use the exact `EnumAdapters1` index.
    Index(u32),
}

/// Resolve a selection against a plain adapter list. Pure CPU.
pub fn select_index(
    adapters: &[AdapterInfo],
    selection: AdapterSelection,
) -> Result<usize, GpuError> {
    match selection {
        AdapterSelection::Auto => preferred_adapter_index(adapters).ok_or(GpuError::NoAdapters),
        AdapterSelection::Index(index) => {
            if (index as usize) < adapters.len() {
                Ok(index as usize)
            } else {
                Err(GpuError::AdapterIndex {
                    index,
                    count: adapters.len() as u32,
                })
            }
        }
    }
}

/// A DXGI adapter plus its metadata and the factory that produced it.
pub struct AdapterEntry {
    info: AdapterInfo,
    adapter: IDXGIAdapter1,
}

impl AdapterEntry {
    /// Metadata for logs and selection.
    pub fn info(&self) -> &AdapterInfo {
        &self.info
    }

    /// The raw adapter, retained for `Device::create` and the W2 swapchain.
    pub fn adapter(&self) -> &IDXGIAdapter1 {
        &self.adapter
    }
}

impl fmt::Debug for AdapterEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdapterEntry")
            .field("info", &self.info)
            .finish()
    }
}

/// The result of one `IDXGIFactory4` enumeration.
pub struct AdapterList {
    factory: IDXGIFactory4,
    entries: Vec<AdapterEntry>,
}

impl AdapterList {
    /// Create the DXGI factory and enumerate every adapter.
    ///
    /// This performs **no** `D3D12CreateDevice` call: `--list-adapters` stays free of D3D12
    /// device creation. D3D12 support for the selected adapter is verified by
    /// [`crate::device::Device::create`].
    pub fn enumerate() -> Result<Self, GpuError> {
        // SAFETY: CreateDXGIFactory1 returns a new, owned COM interface; the generic result
        // type is the interface queried by IID. The call has no pointer arguments.
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }
            .map_err(|error| GpuError::hresult("CreateDXGIFactory1", &error))?;

        let mut entries = Vec::new();
        for index in 0u32.. {
            // SAFETY: the factory is live for the duration of the loop; EnumAdapters1 either
            // returns an owned IDXGIAdapter1 or DXGI_ERROR_NOT_FOUND at the end.
            match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => {
                    // SAFETY: adapter is a live IDXGIAdapter1; GetDesc1 writes a POD descriptor.
                    match unsafe { adapter.GetDesc1() } {
                        Ok(desc) => entries.push(AdapterEntry {
                            info: AdapterInfo::from_desc1(index, &desc),
                            adapter,
                        }),
                        Err(error) => {
                            diag!(
                                Level::Warn,
                                "[dx12-adapter] EnumAdapters1({index}) returned an adapter but \
                                 GetDesc1 failed: HRESULT 0x{:08X}; skipping it",
                                hr_code(&error)
                            );
                        }
                    }
                }
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => {
                    if index == 0 {
                        return Err(GpuError::hresult("EnumAdapters1", &error));
                    }
                    diag!(
                        Level::Warn,
                        "[dx12-adapter] EnumAdapters1({index}) failed: HRESULT 0x{:08X}; \
                         stopping enumeration",
                        hr_code(&error)
                    );
                    break;
                }
            }
        }

        if entries.is_empty() {
            return Err(GpuError::NoAdapters);
        }
        diag!(
            Level::Debug,
            "[dx12-adapter] enumerated {} DXGI adapter(s)",
            entries.len()
        );
        Ok(Self { factory, entries })
    }

    /// The live DXGI factory (needed by the swapchain once W2 creates one per device).
    pub fn factory(&self) -> &IDXGIFactory4 {
        &self.factory
    }

    /// All entries, in `EnumAdapters1` order.
    pub fn entries(&self) -> &[AdapterEntry] {
        &self.entries
    }

    /// Metadata iterator for logs and tests.
    pub fn iter(&self) -> impl Iterator<Item = &AdapterInfo> {
        self.entries.iter().map(AdapterEntry::info)
    }

    /// Number of adapters.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the list is empty (never true for a successful `enumerate`).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The adapter [`preferred_adapter_index`] would choose.
    pub fn preferred(&self) -> Option<&AdapterEntry> {
        self.entries
            .iter()
            .enumerate()
            .max_by_key(|(index, entry)| {
                (
                    preference_score(entry.info()),
                    entry.info().dedicated_video_memory,
                    Reverse(*index),
                )
            })
            .map(|(_, entry)| entry)
    }

    /// Resolve an [`AdapterSelection`].
    pub fn select(&self, selection: AdapterSelection) -> Result<&AdapterEntry, GpuError> {
        match selection {
            AdapterSelection::Auto => self.preferred().ok_or(GpuError::NoAdapters),
            AdapterSelection::Index(index) => {
                self.entries
                    .get(index as usize)
                    .ok_or(GpuError::AdapterIndex {
                        index,
                        count: self.entries.len() as u32,
                    })
            }
        }
    }
}

impl fmt::Debug for AdapterList {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdapterList")
            .field("entries", &self.entries)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(index: u32, name: &str, vendor: u32, vram_gib: u64) -> AdapterInfo {
        AdapterInfo {
            index,
            name: name.to_owned(),
            vendor_id: vendor,
            device_id: index,
            sub_sys_id: 0,
            revision: 0,
            dedicated_video_memory: vram_gib * 1024 * 1024 * 1024,
            dedicated_system_memory: 0,
            shared_system_memory: 0,
            luid: AdapterLuid {
                low_part: index,
                high_part: 0,
            },
            flags: 0,
        }
    }

    #[test]
    fn preferred_selection_chooses_the_amd_discrete_adapter() {
        let adapters = [
            adapter(0, "Intel(R) Arc(TM) Graphics", 0x8086, 2),
            adapter(1, "AMD Radeon(TM) Graphics", AMD_VENDOR_ID, 1),
            adapter(2, "AMD Radeon RX 9070 XT", AMD_VENDOR_ID, 16),
        ];
        assert_eq!(preferred_adapter_index(&adapters), Some(2));
    }

    #[test]
    fn preferred_selection_prefers_the_rdna4_name_over_other_amd_boards() {
        let adapters = [
            adapter(0, "AMD Radeon RX 7900 XTX", AMD_VENDOR_ID, 24),
            adapter(1, "AMD Radeon RX 9070 XT", AMD_VENDOR_ID, 16),
        ];
        assert_eq!(preferred_adapter_index(&adapters), Some(1));
    }

    #[test]
    fn non_amd_systems_still_select_the_largest_hardware_adapter() {
        let adapters = [
            adapter(0, "NVIDIA GeForce RTX 4090", 0x10DE, 24),
            adapter(1, "Intel(R) UHD Graphics", 0x8086, 1),
        ];
        assert_eq!(preferred_adapter_index(&adapters), Some(0));
    }

    #[test]
    fn software_adapters_lose_to_any_hardware_adapter() {
        let mut software = adapter(0, "Microsoft Basic Render Driver", 0x1414, 8);
        software.flags = DXGI_ADAPTER_FLAG_SOFTWARE;
        let adapters = [
            software,
            adapter(1, "AMD Radeon RX 9060 XT", AMD_VENDOR_ID, 8),
        ];
        assert_eq!(preferred_adapter_index(&adapters), Some(1));
        assert!(adapters[0].is_software());
    }

    #[test]
    fn explicit_index_and_out_of_range_are_typed_errors() {
        let adapters = [adapter(0, "AMD Radeon RX 9070 XT", AMD_VENDOR_ID, 16)];
        assert!(matches!(
            select_index(&adapters, AdapterSelection::Index(0)),
            Ok(0)
        ));
        assert!(matches!(
            select_index(&adapters, AdapterSelection::Index(3)),
            Err(GpuError::AdapterIndex { index: 3, count: 1 })
        ));
        assert!(matches!(
            select_index(&[], AdapterSelection::Auto),
            Err(GpuError::NoAdapters)
        ));
    }

    #[test]
    fn luid_text_matches_the_oracle_json_format() {
        let luid = AdapterLuid {
            low_part: 0x1234_5678,
            high_part: 0x0000_00AB,
        };
        assert_eq!(luid.text(), "12345678000000AB");
        let rebuilt = luid.to_windows();
        assert_eq!(rebuilt.LowPart, 0x1234_5678);
        assert_eq!(rebuilt.HighPart, 0x0000_00AB);
    }

    #[test]
    fn adapter_summary_carries_name_vid_vram_and_luid() {
        let info = adapter(2, "AMD Radeon RX 9070 XT", AMD_VENDOR_ID, 16);
        let summary = info.summary();
        assert!(summary.contains("adapter[2]"));
        assert!(summary.contains("AMD Radeon RX 9070 XT"));
        assert!(summary.contains("vid=0x1002"));
        assert!(summary.contains("vram=16384MiB"));
        assert!(summary.contains("rdna4=yes"));
        assert!(summary.contains("vendor=AMD"));
    }
}
