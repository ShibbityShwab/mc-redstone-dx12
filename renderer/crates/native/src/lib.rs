//! `dx12_mc.dll` entrypoint — the only crate that exports JNI symbols.
//!
//! The full export surface (ABI v1, 199 `Java_*` symbols) is generated from
//! `renderer/tools/abi/abi_manifest.json` into [`exports`]; the inventory and Java contract notes
//! live in `renderer/docs/ABI.md`. Every export resolves through `EnvUnowned::with_env`, which
//! catches panics before they cross the JNI boundary (unwinding into the JVM aborts the process).
//!
//! W3 wires the device/resource subset (`renderer/docs/JNI-BRIDGE.md`): [`state`] owns the
//! process-wide W2 device session and the generation-checked handle registry, and [`bridge`]
//! turns its typed errors into Java exceptions. The same session also owns the command layer's
//! shared `CommandSync`/deferred-delete queue and a second registry of command encoders
//! (`CommandContext`s), which the copy/submit/fence exports drive. Every other export is still
//! an ABI v1 stub.

#![deny(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]

pub(crate) mod async_parallel;
pub(crate) mod async_render;
pub(crate) mod blit;
pub(crate) mod bridge;
pub(crate) mod fg_hud;
pub(crate) mod graphics;
pub(crate) mod query_raw;
// The generated export surface carries `#[unsafe(no_mangle)]`, which the crate-level
// `deny(unsafe_code)` would otherwise reject. The allowance is scoped to the JNI boundary only;
// every hand-written module below (`state`, `bridge`) keeps its own narrow allow + SAFETY notes.
#[allow(unsafe_code)]
pub mod exports;
pub(crate) mod state;
pub(crate) mod surface_dump;
pub(crate) mod surface_raw;
