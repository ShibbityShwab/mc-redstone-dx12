//! D3D12 core: device, queues, heaps, PSO cache, barriers, copies, swapchain (W2).
//!
//! Contract types in this crate encode hazards that repeatedly broke the C++ renderer:
//! explicit buffer stride/size, 64-byte SBT starts, reversed-Z sky sentinels, descriptor-range
//! identity, and per-context RTV/DSV heaps.

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub mod contracts;

/// Human-readable name of the backend implemented by this crate.
pub fn backend_name() -> &'static str {
    "Redstone D3D12 (Rust)"
}
