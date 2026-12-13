//! `dx12_mc.dll` entrypoint — the only crate that exports JNI symbols.
//!
//! The full export surface (ABI v1, 199 `Java_*` symbols) is generated from
//! `renderer/tools/abi/abi_manifest.json` into [`exports`]; the inventory and Java contract notes
//! live in `renderer/docs/ABI.md`. Every export resolves through `EnvUnowned::with_env`, which
//! catches panics before they cross the JNI boundary (unwinding into the JVM aborts the process).
//! In W0 every body returns a safe default; each wave replaces its stubs with real behaviour.

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod exports;
