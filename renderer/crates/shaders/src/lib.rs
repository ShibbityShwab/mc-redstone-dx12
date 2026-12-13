//! HLSL catalog, embedding and provenance for the Redstone renderer (W0/W1).
//!
//! This crate is the single place that knows *which shaders exist*, *where their
//! source lives*, *how each one is compiled* and *what content hash it has*. It
//! exists so the Rust port cannot silently compile different text than the C++
//! oracle, and so a log line can prove which shader revision ran without a GPU
//! or a compiler.
//!
//! # What is embedded
//!
//! The four authored HLSL sources (`native/shaders/*.hlsl`) are embedded with
//! [`include_str!`], so Cargo tracks them: editing a `.hlsl` rebuilds this crate
//! and changes [`hash`]. The generated C++ copies (`native/src/*_hlsl.h`) are
//! *not* embedded; [`oracle_header_sync`] compares their recorded SHA-256
//! against the embedded source instead.
//!
//! Shaders the C++ build compiles from inline C++ literals or ships as checked-in
//! DXIL blobs have no `.hlsl` source. They are catalogued by name/path in
//! [`PENDING_SHADERS`] — not copied — with the TODO that retires each one. See
//! `renderer/docs/SHADERS.md` for the policy and the per-shader mapping.
//!
//! # What this crate does not do
//!
//! W1 is catalog + embed + hash only. It does not call DXC or `D3DCompile` and
//! does not contain a `build.rs`: compilation is owned by the wave that consumes
//! the artifact, and `cargo test -p redstone-shaders` must run without DXC, a
//! GPU, or Minecraft (see `PORTING-MANIFEST-rt.md` §6 for the build-time plan).
//!
//! # Example
//!
//! ```
//! use redstone_shaders::{ALL_SHADERS, ShaderId, compile_path, entry, hash, source, target};
//!
//! let id = ShaderId::RtSunConeShadow;
//! assert!(!source(id).is_empty());
//! assert_eq!(target(id).as_str(), "lib_6_3");
//! assert_eq!(compile_path(id).as_str(), "runtime-dxc");
//! assert!(entry(id).contains("RayGen"));
//! assert_ne!(hash(id), 0);
//! assert_eq!(ALL_SHADERS.len(), ShaderId::ALL.len());
//! ```

#![forbid(unsafe_code)]

pub mod catalog;
pub mod digest;

pub use catalog::{
    ALL_SHADERS, CPP_RT_LIBRARY_COUNT, CompilePath, EntryKind, EntryPoint, HeaderSync,
    PENDING_SHADERS, PendingShader, ShaderDesc, ShaderId, compile_path, descriptor, entry, hash,
    manifest, oracle_header_sync, provenance_line, rt_library_count, source, source_sha256, target,
};
pub use digest::{fnv1a64, normalize_newlines, sha256, sha256_hex};
