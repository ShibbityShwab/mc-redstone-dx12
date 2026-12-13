//! AMD FidelityFX SDK 2.4 integration (W5): FSR4 upscaling, Frame Generation, Ray Regeneration,
//! Radiance Caching. The SDK is loaded at runtime from app-local signed DLLs; never vendor binaries.

#![allow(dead_code)]

/// Reported when the AMD signed runtime DLLs are missing or unusable.
#[derive(Debug, thiserror::Error)]
pub enum FfxError {
    #[error("FidelityFX runtime not loaded")]
    NotLoaded,
}

