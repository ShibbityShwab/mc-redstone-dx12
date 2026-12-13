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

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub mod contracts;
pub mod footprint;

/// Human-readable name of the backend implemented by this crate.
pub fn backend_name() -> &'static str {
    "Redstone D3D12 (Rust)"
}
