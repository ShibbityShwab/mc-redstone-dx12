//! JNI ABI v1 boundary for Redstone Render.
//!
//! The Java class is `com.xgdt.dx12.dx12.Dx12Native`. The generated symbol list and the
//! per-method records live in `renderer/docs/ABI.md`; `redstone-native` owns the actual
//! `#[unsafe(no_mangle)]` exports. This crate holds only boundary-safe types/helpers so the
//! rendering crates never depend on `jni`.

/// Version of the Java <-> native contract this tree targets.
pub const ABI_VERSION: u32 = 1;

/// Name of the DLL the Java adapter loads.
pub const DLL_NAME: &str = "dx12_mc.dll";

