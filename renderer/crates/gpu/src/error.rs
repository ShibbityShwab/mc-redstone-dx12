//! Typed errors for the D3D12 device foundation (W2).
//!
//! Every fallible operation in [`crate::adapter`], [`crate::device`] and [`crate::fence`]
//! returns a [`GpuError`]; no public API panics. HRESULTs are preserved as raw `u32` values so
//! the diagnostic channel can format them exactly like the frozen C++ oracle's `hrText`
//! (`HRESULT 0x%08X`) without depending on a particular `windows` wrapper.

use thiserror::Error;

use redstone_diag::dred;

use crate::adapter::{ALLOW_UNSUPPORTED_ENV, AdapterClass, PRODUCT_REQUIREMENT};

/// An HRESULT code as an unsigned 32-bit value.
pub type Hr = u32;

/// Convert a `windows` error into the raw HRESULT code.
///
/// `windows::core::Error::code()` returns `HRESULT(i32)`; the low 32 bits are exactly what the
/// C++ `hrText` helper printed (`(unsigned)hr`), including the high bit for DXGI failures.
pub fn hr_code(error: &windows::core::Error) -> Hr {
    error.code().0 as Hr
}

/// A typed D3D12/DXGI failure.
///
/// The variants keep the failing site (`context`, `site`) so the caller can append the same
/// line to a JNI-visible error string, as `renderer/docs/DIAG.md` §8 requires.
#[derive(Debug, Error)]
pub enum GpuError {
    /// A Win32/DXGI/D3D12 call failed with a non-device-lost HRESULT.
    #[error("{context} failed: HRESULT 0x{hr:08X}")]
    Hresult {
        /// Static call-site label, for example `"CreateCommandQueue"`.
        context: &'static str,
        /// Raw HRESULT code.
        hr: Hr,
    },

    /// DXGI returned no adapters at all.
    #[error("no DXGI adapters were returned by EnumAdapters1")]
    NoAdapters,

    /// An explicit adapter index was requested but does not exist.
    #[error("adapter index {index} is out of range (found {count} adapters)")]
    AdapterIndex {
        /// Requested index.
        index: u32,
        /// Number of adapters that were enumerated.
        count: u32,
    },

    /// The selected adapter is not an AMD RDNA4 board: the product refuses it (PRODUCT §0.3,
    /// porting-manifest tier R0 "refuse, do not degrade").
    ///
    /// The message is the user-facing unsupported-GPU reason. It carries
    /// [`PRODUCT_REQUIREMENT`], which the Java `AdapterGate` matches to turn the JNI
    /// `IllegalStateException` into the product refusal, and [`ALLOW_UNSUPPORTED_ENV`], the
    /// documented oracle/testing override.
    #[error(
        "unsupported GPU: adapter \"{name}\" (vendor=0x{vendor_id:04X}, class={}) is not an AMD \
         RDNA4 board; {PRODUCT_REQUIREMENT}; non-RDNA4 GPUs are unsupported on this product line \
         (set {ALLOW_UNSUPPORTED_ENV}=1 only for the frozen oracle/parity lane or an offscreen \
         probe)",
        class.label()
    )]
    UnsupportedAdapter {
        /// `DXGI_ADAPTER_DESC1::Description` of the selected adapter.
        name: String,
        /// `DXGI_ADAPTER_DESC1::VendorId`.
        vendor_id: u32,
        /// The product-gate classification that caused the refusal.
        class: AdapterClass,
    },

    /// The device's graphics capabilities miss a requirement the shipped renderer cannot work
    /// without (`renderer/docs/DEVICE.md` §3.2).
    ///
    /// Only the hard [`crate::caps::PRODUCT_GRAPHICS_REQUIREMENT`] can produce this; optional,
    /// Agility-only and preview capabilities are notes, never refusals. The text repeats the
    /// product requirement so a refusal crossing JNI still matches the Java `AdapterGate`.
    #[error("unsupported graphics capabilities: {failures}; {requirement}")]
    UnsupportedGraphicsCaps {
        /// Semicolon-separated `cap=actual<required` list, for example
        /// `"dxr=0.0<1.0;sm=6.0<6.5"`.
        failures: String,
        /// Verbatim [`crate::caps::PRODUCT_GRAPHICS_REQUIREMENT`].
        requirement: &'static str,
    },

    /// `D3D12CreateDevice` failed at every feature level this foundation requests.
    #[error("D3D12CreateDevice failed at feature levels {levels} (last HRESULT 0x{last_hr:08X})")]
    DeviceCreation {
        /// Human-readable list of requested feature levels.
        levels: &'static str,
        /// HRESULT of the last attempt.
        last_hr: Hr,
    },

    /// `D3D12CreateDevice` reported success but returned no interface.
    #[error("D3D12CreateDevice succeeded but returned no ID3D12Device")]
    DeviceMissing,

    /// `CreateCommandSignature` reported success but returned no interface.
    #[error("CreateCommandSignature succeeded but returned no ID3D12CommandSignature")]
    CommandSignatureMissing,

    /// A call failed with one of the three device-removal HRESULTs.
    ///
    /// `report` is the exact `[dx12-device] DEVICE LOST ...` line that was written to the
    /// diagnostic sink; append it to any error crossing the JNI boundary.
    #[error("device lost at {site}: {report}")]
    DeviceLost {
        /// Static call-site label.
        site: &'static str,
        /// Failing HRESULT (DEVICE_REMOVED / HUNG / RESET).
        hr: Hr,
        /// The single device-lost line written through `redstone_diag::dred`.
        report: String,
    },

    /// `Fence::wait` timed out before the requested value completed.
    #[error(
        "fence wait timed out after {timeout_ms} ms (waiting for value {value}, completed {completed})"
    )]
    FenceTimeout {
        /// Requested fence value.
        value: u64,
        /// Value observed when the wait expired.
        completed: u64,
        /// Timeout supplied to `WaitForSingleObject`, in milliseconds.
        timeout_ms: u32,
    },

    /// `WaitForSingleObject` returned a failure code.
    #[error("WaitForSingleObject returned WAIT_EVENT {code}")]
    WaitFailed {
        /// Raw `WAIT_EVENT` value.
        code: u32,
    },

    /// A helper thread could not be started (fence monitor, async worker bookkeeping).
    #[error("{context} failed: {message}")]
    ThreadSpawn {
        /// Static call-site label.
        context: &'static str,
        /// The OS error text.
        message: String,
    },
}

impl GpuError {
    /// Build an [`GpuError::Hresult`] from a `windows` error.
    pub fn hresult(context: &'static str, error: &windows::core::Error) -> Self {
        Self::Hresult {
            context,
            hr: hr_code(error),
        }
    }

    /// Build a device-lost error from an already-formatted report line.
    pub fn device_lost(site: &'static str, hr: Hr, report: String) -> Self {
        Self::DeviceLost { site, hr, report }
    }

    /// The raw HRESULT carried by this error, when it has one.
    pub fn hr(&self) -> Option<Hr> {
        match self {
            Self::Hresult { hr, .. }
            | Self::DeviceCreation { last_hr: hr, .. }
            | Self::DeviceLost { hr, .. } => Some(*hr),
            Self::WaitFailed { code } => Some(*code),
            Self::ThreadSpawn { .. } => None,
            Self::NoAdapters
            | Self::AdapterIndex { .. }
            | Self::UnsupportedAdapter { .. }
            | Self::UnsupportedGraphicsCaps { .. }
            | Self::DeviceMissing
            | Self::CommandSignatureMissing
            | Self::FenceTimeout { .. } => None,
        }
    }

    /// Whether this error is the product gate's unsupported-GPU refusal.
    pub fn is_unsupported_adapter(&self) -> bool {
        matches!(self, Self::UnsupportedAdapter { .. })
    }

    /// Whether this error is the graphics capability gate's refusal.
    pub fn is_unsupported_graphics_caps(&self) -> bool {
        matches!(self, Self::UnsupportedGraphicsCaps { .. })
    }

    /// Whether this error represents a removed/hung/reset device.
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::DeviceLost { .. } => true,
            _ => self.hr().is_some_and(dred::is_device_lost_hr),
        }
    }

    /// The static context/site label carried by this error.
    pub fn site(&self) -> Option<&'static str> {
        match self {
            Self::Hresult { context, .. } => Some(context),
            Self::DeviceLost { site, .. } => Some(site),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redstone_diag::dred::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED};

    #[test]
    fn hresult_formatting_matches_the_oracle_hr_text() {
        let error = GpuError::Hresult {
            context: "CreateCommandQueue",
            hr: DXGI_ERROR_DEVICE_REMOVED,
        };
        assert_eq!(
            error.to_string(),
            "CreateCommandQueue failed: HRESULT 0x887A0005"
        );
        assert_eq!(error.hr(), Some(DXGI_ERROR_DEVICE_REMOVED));
        assert!(error.is_device_lost());
        assert_eq!(error.site(), Some("CreateCommandQueue"));
    }

    #[test]
    fn non_lost_hresults_are_not_classified_as_device_lost() {
        let error = GpuError::Hresult {
            context: "CreateDXGIFactory1",
            hr: 0x8000_4005, // E_ACCESSDENIED
        };
        assert!(!error.is_device_lost());
        assert_eq!(error.hr(), Some(0x8000_4005));
    }

    #[test]
    fn fence_timeout_has_no_hresult_but_keeps_both_fence_values() {
        let error = GpuError::FenceTimeout {
            value: 7,
            completed: 4,
            timeout_ms: 1_000,
        };
        assert_eq!(error.hr(), None);
        assert!(!error.is_device_lost());
        assert_eq!(
            error.to_string(),
            "fence wait timed out after 1000 ms (waiting for value 7, completed 4)"
        );
    }

    #[test]
    fn device_lost_keeps_the_report_and_the_hr() {
        let error = GpuError::device_lost(
            "mapBuffer",
            DXGI_ERROR_DEVICE_HUNG,
            "[dx12-device] DEVICE LOST at mapBuffer: hr=HRESULT 0x887A0006".to_owned(),
        );
        assert!(error.is_device_lost());
        assert_eq!(error.hr(), Some(DXGI_ERROR_DEVICE_HUNG));
        assert!(error.to_string().contains("mapBuffer"));
        assert!(error.to_string().contains("DEVICE LOST"));
    }

    #[test]
    fn the_unsupported_gpu_refusal_is_typed_clear_and_java_matchable() {
        let error = GpuError::UnsupportedAdapter {
            name: "NVIDIA GeForce RTX 4090".to_owned(),
            vendor_id: 0x10DE,
            class: AdapterClass::NonAmd,
        };
        assert!(error.is_unsupported_adapter());
        assert!(!error.is_device_lost());
        assert_eq!(error.hr(), None);
        let text = error.to_string();
        // The Java AdapterGate matches this exact product requirement to distinguish a product
        // refusal from an ordinary device failure.
        assert!(
            text.contains("AMD RDNA4 + AMD FidelityFX SDK 2.4 required"),
            "{text}"
        );
        assert!(text.contains("NVIDIA GeForce RTX 4090"), "{text}");
        assert!(text.contains("vendor=0x10DE"), "{text}");
        assert!(text.contains("class=non-amd"), "{text}");
        assert!(text.contains("DX12_ALLOW_UNSUPPORTED_ADAPTER=1"), "{text}");
    }

    #[test]
    fn the_graphics_capability_refusal_is_typed_and_names_the_requirement() {
        let error = GpuError::UnsupportedGraphicsCaps {
            failures: "dxr=0.0<1.0;sm=6.0<6.5".to_owned(),
            requirement: crate::caps::PRODUCT_GRAPHICS_REQUIREMENT,
        };
        assert!(error.is_unsupported_graphics_caps());
        assert!(!error.is_unsupported_adapter());
        assert!(!error.is_device_lost());
        assert_eq!(error.hr(), None);
        let text = error.to_string();
        assert!(text.contains("dxr=0.0<1.0;sm=6.0<6.5"), "{text}");
        // The Java AdapterGate matches this substring to keep the product message.
        assert!(
            text.contains("AMD RDNA4 + AMD FidelityFX SDK 2.4 required"),
            "{text}"
        );
    }
}
