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
//! The authored HLSL sources are embedded with [`include_str!`] from
//! `renderer/crates/shaders/hlsl/`, so Cargo tracks them: editing a `.hlsl`
//! rebuilds this crate and changes [`hash`]. W7 moved the last three RT libraries
//! (and NRC's pinned copy) out of `native/shaders/`; the C++ tree is now
//! provenance at tag `cpp-reference-2026-12-13`, not a build input. The generated
//! C++ copies (`native/src/*_hlsl.h` at that tag) are *not* embedded;
//! [`oracle_header_sync`] compares their recorded SHA-256 against the embedded
//! source instead, which keeps the stale NRC header documented (W5.4).
//!
//! Shaders the C++ build compiles from inline C++ literals have been extracted into
//! `renderer/crates/shaders/hlsl/` (the W3 present family, W5.6 Ray Regeneration, W5.2 capture MV,
//! and the 2026-12-14 blit/HDR/CAS/frame-generation extraction), so the Rust tree owns every shader
//! text W7 needs. [`PENDING_SHADERS`] now holds only stages that are already Rust rewrites (their
//! C++ literal is the pinned oracle reference) and checked-in DXIL blobs to replace or drop; each
//! row carries a [`PendingDisposition`] and a re-derivable [`PendingPin`]. See
//! `renderer/docs/SHADERS.md` for the policy and the per-shader mapping.
//!
//! # Build-time compilation (W4.2)
//!
//! [`build.rs`](../build.rs) is the plan `PORTING-MANIFEST-rt.md` §6 chose: when the machine has a
//! DXC (`dxc.exe`), the RT libraries are compiled at build time (`-T lib_6_3 -O3 -HV 2018`), one
//! artifact per define set, and [`artifacts`] exposes them with the compiler's version. The
//! authored sun-cone library's shipped profile (`spp=4`, `angle=0.2670°`, dynamic pattern) is
//! baked; every other define set compiles in-process through `redstone_rt::dxc` (the retained
//! diagnostic/live-tuning fallback). Without DXC the artifact table is empty and `cargo build`
//! still succeeds; `cargo test -p redstone-shaders` never needs a GPU or a running client, and
//! its hash/layout tests never need DXC either.
//!
//! [`uniforms`] is the shared 512-byte `ShaderPackUniforms` block (336-byte mask prefix) with
//! size/offset tests, so the mask, radiance and reflections passes read one layout.
//!
//! # Example
//!
//! ```
//! use redstone_shaders::{ALL_SHADERS, ShaderId, compile_path, entry, hash, source, target};
//!
//! let id = ShaderId::RtSunConeShadow;
//! assert!(!source(id).is_empty());
//! assert_eq!(target(id).as_str(), "lib_6_3");
//! assert_eq!(compile_path(id).as_str(), "build-time-dxc");
//! assert!(entry(id).contains("RayGen"));
//! assert_ne!(hash(id), 0);
//! assert_eq!(ALL_SHADERS.len(), ShaderId::ALL.len());
//! ```

#![forbid(unsafe_code)]

pub mod artifacts;
pub mod catalog;
pub mod digest;
pub mod options;
pub mod uniforms;

pub use artifacts::{
    BakedArtifact, SunConeDefines, baked_artifacts, baked_count, baked_dxc, find as find_artifact,
    find_entry as find_shader_entry,
};
pub use catalog::{
    ALL_SHADERS, CPP_RT_LIBRARY_COUNT, CompilePath, EntryKind, EntryPoint, HeaderSync,
    PENDING_SHADERS, PendingDisposition, PendingPin, PendingShader, ShaderDesc, ShaderId,
    compile_path, descriptor, entry, hash, manifest, oracle_header_sync, provenance_line,
    rt_library_count, source, source_sha256, target,
};
pub use digest::{fnv1a64, normalize_newlines, sha256, sha256_hex};
pub use uniforms::{
    FRAME_UNIFORM_BYTES, FrameUniforms, MASK_PREFIX_BYTES, UNIFORM_FRAMES, UNIFORM_SLOT_BYTES,
};
