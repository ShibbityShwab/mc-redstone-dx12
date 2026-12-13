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

#![allow(dead_code)]

pub mod packed_vertex;
