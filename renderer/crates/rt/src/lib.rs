//! Hardware ray tracing: BLAS/TLAS, SBT, sun shadows, G-buffer, hand denoise, motion (W4).
//!
//! Pure leaves land before the device work:
//!
//! * [`packed_vertex`] — behavioural port of the 26.4 packed terrain-face
//!   decoder (`native/src/dx12_rt_scene.cpp:861-1035`): 32 B face records, a
//!   shared 128 B baked-quad palette, the same face/palette scan and the same
//!   rejection rules. Reading that stream as a float3 vertex array is the bug
//!   that put `Y ~ ±1e8` into the BLAS (AGENTS.md §6). Contract and evidence:
//!   `renderer/docs/VERTEX-DECODE.md`.
//!
//! The first device-facing unit is [`dxr`] (W4.0): a real BLAS/TLAS → RTPSO →
//! `DispatchRays` → readback path behind `dx12RunDxrSmokeTest`, with the runtime
//! DXC compile, the 64-byte SBT-start contract and the W2 command layer reused
//! where it exists. Milestone contract, GPU evidence and the deferred scene work
//! are in `renderer/docs/RT.md`.

#![deny(unsafe_code)]
#![allow(dead_code)]

pub mod compute;
pub mod dxr;
pub mod gbuffer;
pub mod glass;
pub mod hand_denoise;
pub mod hit_attributes;
pub mod lights;
pub mod materials;
pub mod packed_vertex;
// Offscreen path-tracing prototype (opt-in, not wired into the client/native default).
pub mod path_trace;
// W4.1: the scene registry (CPU decode/upload), the acceleration-structure builder and the raw
// list helpers they share. The JNI bridge in `redstone-native` owns one `accel::AccelScene` per
// session; `scene` and `accel` are the port's `{scene,accel}` units (`PORTING-MANIFEST-rt.md` §2).
pub mod accel;
pub mod radiance;
mod raw;
pub mod reflections;
pub mod rtpso;
pub mod scene;
pub mod stats;
pub mod sun_mask;
// W4.7 follow-up: the true surface-class mask (one primary-coverage ray for the reversed-Z far
// band) that replaces the G-buffer's depth-as-classification rule. Rust-owned; no C++ oracle.
pub mod surface_class;
