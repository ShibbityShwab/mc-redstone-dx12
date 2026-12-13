//! D3D12 core: device, queues, heaps, PSO cache, barriers, copies, swapchain (W2).
//!
//! Contract types in this crate encode hazards that repeatedly broke the C++ renderer:
//! explicit buffer stride/size, 64-byte SBT starts, reversed-Z sky sentinels, descriptor-range
//! identity, and per-context RTV/DSV heaps.
//!
//! [`footprint`] is the W1 leaf that owns texture-copy footprint math: the
//! `blockSizeFor` / `rowBytesFor` / `rowCountFor` / `alignUp64` /
//! `packedCopyIsLegal` / `repackCompactRows` set from the frozen C++ oracle
//! plus the two copy plans the W2 `copy` module consumes. It is pure math and
//! has no D3D12 dependency; the contract and incident map is
//! `renderer/docs/FOOTPRINT.md`.
//!
//! The W2 device foundation lives in [`adapter`], [`device`], [`fence`] and [`error`]: DXGI
//! adapter selection, `D3D12CreateDevice` (FL 12_2 then 12_1), the direct queue, the queue
//! fence, the debug-layer/DRED wiring and the typed `GpuError`. The `windows` crate is a
//! dependency of this crate only for those modules; `contracts` and `footprint` remain pure
//! CPU. The ownership, adapter-policy, validation and device-lost contracts are
//! `renderer/docs/DEVICE.md`.

#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]
#![allow(dead_code)]

pub mod adapter;
pub mod contracts;
pub mod device;
pub mod error;
pub mod fence;
pub mod footprint;

pub use adapter::{AdapterEntry, AdapterInfo, AdapterList, AdapterLuid, AdapterSelection};
/// Alias matching the porting manifest's module name (`redstone-gpu::format`).
pub use device::formats as format;
pub use device::{
    Device, DeviceCaps, DeviceConfig, FormatSupport, Queue, device_smoke_test, formats,
    resolve_validation_plan,
};
pub use error::GpuError;
pub use fence::{DEFAULT_WAIT_TIMEOUT, Fence, FenceValues};

/// Human-readable name of the backend implemented by this crate.
pub fn backend_name() -> &'static str {
    "Redstone D3D12 (Rust)"
}
