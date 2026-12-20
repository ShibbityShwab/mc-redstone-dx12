# 26.4 packed terrain vertex decode (`redstone-rt::packed_vertex`)

Status: W1 pure leaf, implemented 2026-12-13 on branch `redstone-render`; typed attribute decode and
padding hardening added 2026-12-20 (P-020a) from the 26.4 `SectionBufferBuilder` bytecode and
`terrain.vsh`. Ported from the frozen C++ oracle (tag `cpp-reference-2026-12-13`) with no GPU/client
work. Code:
`renderer/crates/rt/src/packed_vertex.rs`; crate docs: `renderer/crates/rt/src/lib.rs`.
Porting context: `renderer/docs/PORTING-MANIFEST-rt.md` §2A, §8 step 2.

## 1. Why this exists

Minecraft 26.4 replaced the chunk-section terrain vertex buffer with a **packed face** stream that the
terrain shader (`assets/minecraft/shaders/core/terrain.vsh`) reads through a `usamplerBuffer`. It is not
a vertex array: one record describes a whole face, and the four corner positions live in a shared
palette.

The old renderer fed those bytes to `D3D12_RAYTRACING_GEOMETRY_DESC` as `R32G32B32_FLOAT` at 32 B stride,
so each BLAS "vertex" became `reinterpret(posPacked, colour, brightness)`:

```
vertex 0 = (1.3e-38, 8.1e+07, -5.9e+29)        // one captured section
```

The TLAS filled with astronomical sliver triangles pinned to every section's x-plane. Any tilted shadow
ray crossed one within a few blocks, so every interior geometry pixel was shadowed while the sky stayed
lit: binary mask, 0 % penumbra, ~3x darker at a 35° sun than at the zenith. This is the AGENTS.md §6
hazard; the root cause is proven in `docs/archive/RT-TLAS-VERTEX-DECODE-2026-12-09.md` (raw mask 0.306 →
0.696 at `t-09000`, `tris=1,481,544`, `tlasFail=0` after the fix).

## 2. The format

### 2.1 Face record — 32 B, 8 little-endian `u32` words

| Word | Byte offset | Field | Meaning |
|---|---|---|---|
| `w0` | 0 | `posPacked` | `x \| y<<8 \| z<<16`; each byte decodes as `(byte - 7) / 15` (section-local block coordinate, unsigned bytes, 1/15-block quantum) |
| byte +4 | 4 | ignored | never written by `SectionBufferBuilder.addQuad`; the low byte of raw `w1` is not colour |
| bytes +5..8 | 5 | `r, g, b` | colour/tint; vanilla writes `ARGB.toABGR(color)` unaligned at +5 and `terrain.vsh` reads `unpackUnorm(word1).yzw` |
| `w2` | 8 | brightness | four per-corner bytes; corner 0 is the low byte and the shader uses `byte / 255` |
| `w3` | 12 | light corners 0/1 | low 16 bits are corner 0, high 16 bits are corner 1 |
| `w4` | 16 | light corners 2/3 | low 16 bits are corner 2, high 16 bits are corner 3 |
| `w5` | 20 | `bakedQuadIndex` | selects a 128 B entry in the trailing palette |
| `w6` | 24 | padding | never written by 26.4; ignored, may be arbitrary |
| `w7` | 28 | padding | never written by 26.4; ignored, may be arbitrary |

`w0` never uses bits 24..31; a baked-corner `float` (e.g. `0.031f == 0x3CF5C28F`) always sets at least one
of them. That asymmetry is what separates the face region from the palette during the scan.

The brightness word at +8 overwrites the byte that would have been a fourth colour byte at +8. Each 16-bit
light-map coordinate is split by the shader into two bytes (`unpackUnorm(lightCoordUint).xy`), so the typed
accessor keeps the 16-bit word and offers a normalized `(low byte / 255, high byte / 255)` pair.

### 2.2 Baked palette — 128 B per shared quad, four 32 B corners

| Corner offset | Field | Use |
|---|---|---|
| +0 | `float3` | sub-quantum corner offset, added to the per-face base position |
| +12 | two little-endian `float`s | atlas `(u, v)` for this corner, copied verbatim from `BakedQuad.packedUV(corner)` |
| +20 | 12 B | padding; never written by 26.4, never read by the decoder (it is not a marker) |

The palette is a **set of orientation quads shared by all faces with the same `bakedQuadIndex`**, not one
baked record per face. The first captured section proves it: its 29 face records reference indices 0..5
and are followed by exactly `6 × 128 B`, and those six entries are the six faces of a unit cube. A
captured corner offset is `0.0` or `1.0`; combined with a block-corner base it reconstructs the
block-space quad exactly.

For the captured fixture, palette entry 0 carries the atlas UVs
`(61/64, 17/64)`, `(61/64, 35/128)`, `(123/128, 35/128)`, `(123/128, 17/64)`. Bytes +20..31 of every
corner are untouched heap padding: the old note calling +20 a `0xFFFFFFFF` marker was wrong.

Note for anyone comparing this with the port brief: the `(byte - 7) / 15` rule applies to the **per-face
base position bytes** (`w0`), not to the corner offsets. In the frozen oracle the four corner offsets are
little-endian `float32` read with `loadF32` (`dx12_rt_scene.cpp:999-1001`); the capture's offsets are
exactly `0.0`/`1.0`. This port follows the oracle.

### 2.3 Position equation and quad expansion

```
position(corner) = decode(posPacked).xyz + palette[bakedQuadIndex][corner].xyz
indices(face f)  = [4f+0, 4f+1, 4f+2, 4f+2, 4f+3, 4f+0]      // two triangles
normal(face)     = normalize(Newell(corners[0..4]))          // f64 accumulation, f32 result
```

The four corners share one `posPacked` (vanilla's `unpackPosition()` is per face). Triangle winding is
whatever the palette encodes. The DXR TLAS still uses `TRIANGLE_CULL_DISABLE` and does not need a normal,
but the decoded face now carries a computed geometric normal for attribute consumers. Newell's method is
used in quad corner order (so it is stable for slightly non-planar quads), accumulated in `f64` and
normalized to `f32`; it points outward for the six faces of the captured block. A degenerate or
non-finite quad yields `[0.0, 0.0, 0.0]` rather than NaN.

### 2.4 Recognition and rejection rules (geometry rules preserved)

1. **Face count is scanned only as a hint, then validated.** The raw scan counts from record 0 while
   `posPacked >> 24 == 0` and `bakedQuadIndex < byte_len / 32` (the buffer's record capacity, palette
   included). The Java caller passes a byte-derived count (`remaining()/faceSize`), which over-counts; the
   capture logs `javaVerts=53` against the real `faces=29`. The raw scan also depends on palette padding: a
   palette corner whose first offset is exactly `0.0` (`word0 == 0`) looks face-like when its unwritten
   +20 word happens to be below capacity. `decode_section` therefore tries the scanned count first and,
   if that decomposition fails validation, tries shorter counts in descending order only while every
   dropped record has `posPacked == 0` (the only face-like word a real 0.0 palette offset can produce). The
   first candidate that passes palette/index/range validation wins; if none does, the error from the
   scanned count is returned. `scan_face_count` exposes the same validated count when the stream fully
   decodes (for example 29 rather than 31 on zero-padded fixture bytes), falling back to the syntactic
   count only as a diagnostic hint for malformed streams. `decode_section_with_face_count` bypasses the
   scan when compile metadata supplies the exact count.
2. **The palette is the trailing region** after the recovered face bytes: `floor((len - faces*32) / 128)`
   complete entries. A partial trailing entry is ignored, exactly like the oracle's integer division.
3. **A missing palette rejects the section.** There is no base-only fallback: a BLAS-less section must
   never be reported as "brighter" (archived fix note, "What ships").
4. **An out-of-range `bakedQuadIndex` rejects the section.**
5. **At least 99 % of decoded corners must land in `[-1, 17]^3`** (one 16-block section plus slack).
   The oracle computes the fraction in `double` and narrows to `f32`; the port keeps that order.

`DecodedSection` reports `faces`, `baked_quads`, `positions`, `indices`, `rgb`, `brightness`, `lightmap`,
`uvs`, `normals`, `in_range` and `bounds`. The C++ `outMode` output (always `0` on success) was dead and
is not exposed.

The ignored bytes are never read: face +4, face +24..31, and baked-corner +20..31. A padding-mutation test
fills them with `0x00`, `0xAA` and `0xFF` and requires bit-identical `DecodedSection`s.

## 3. The oracle: exactly one authoritative decode path

| Location | Role | Authoritative? |
|---|---|---|
| `native/src/dx12_rt_scene.cpp:861-897` | format comment: layout, the bug, the equation | documentation |
| `native/src/dx12_rt_scene.cpp:899-914` | `kDecodeLo/Hi`, `loadU32`, `loadF32` | helpers |
| `native/src/dx12_rt_scene.cpp:918-1035` | **`decodePackedTerrain`** — scan, palette, expansion, gate | **yes, the only decoder** |
| `native/src/dx12_rt_scene.cpp:1039-1101` | `rtUpdateSection` calls it for every SOLID/CUTOUT section | consumer |
| `native/src/dx12_rt_scene.cpp:1081-1100` | TRANSLUCENT (water): faces + cached SOLID palette concatenated before decode | consumer |
| `native/src/dx12_rt_scene.cpp:1107-1115` | caches the SOLID palette tail in `gSectionPalette` | consumer |
| `native/src/dx12_rt_scene.cpp:1163-1182` | "OLD-float3-read" bounds, computed from the *same bytes* as `float3` | **diagnostic only** — not a decoder, do not port as one |
| `java-mod/.../Dx12RtScene.java:166-206` | `probePackedStream`: one-shot, base positions only | **diagnostic only** |
| `java-mod/.../Dx12RtScene.java:214-234,253-289,313-331` | upload contract: byte range = `stride × count`, shared placeholder index buffer | consumer |
| `docs/archive/RT-TLAS-VERTEX-DECODE-2026-12-09.md` §"The fix" step 2 | "base + baked when inside, else 1/15 grid alone" | **obsolete**: not in the frozen live code; the live decoder rejects a section with no usable palette. Do not resurrect it. |

So when someone asks "which decode path wins": **`decodePackedTerrain` at `dx12_rt_scene.cpp:918`
(the one called from `:1101`) is the oracle.** The float3 block at `:1163` exists to log how bad the old
interpretation was; the Java probe is a log-only sanity check; the fallback described in the archived
doc is not in the frozen code (the live decoder rejects instead).

`vertexBufferFaceSize()` does not exist in native code. It is a Java-side
`ChunkSectionLayer.vertexBufferFaceSize()` call (32 B for SOLID/CUTOUT), passed to JNI as a stride-like
number; native hard-codes 32 B face records and 128 B baked quads. The Rust module makes both typed
constants (`FACE_STRIDE`, `BAKED_QUAD_STRIDE`).

The frozen C++ oracle only consumes positions and indices. The typed RGB/brightness/lightmap/UV accessors,
computed normals, and padding-independent face-count validation are Rust-side extensions grounded in the
26.4 `SectionBufferBuilder` bytecode and `terrain.vsh`; they do not change the oracle's geometry equations,
recognition prefix, palette coverage rule, or 99 % range gate.

## 4. API summary

```rust
use redstone_rt::packed_vertex::{
    decode_section, decode_section_with_face_count, decode_face, scan_face_count, face_capacity,
    BakedPalette, DecodedSection, DecodeError, Face, PackedFace,
};

let section: DecodedSection = decode_section(&bytes)?;
let positions: Vec<f32> = section.flat_positions(); // stride 12, the live BLAS layout
let with_metadata = decode_section_with_face_count(&bytes, face_count_from_compile)?;
```

| Item | Contract |
|---|---|
| `FACE_STRIDE = 32`, `CORNER_STRIDE = 32`, `BAKED_QUAD_STRIDE = 128` | layout constants asserted by tests |
| `CORNERS_PER_FACE = 4`, `INDICES_PER_FACE = 6`, `QUAD_INDICES = [0,1,2,2,3,0]` | quad expansion |
| `POSITION_BIAS = 7`, `POSITION_QUANTUM = 15.0` | `(byte - 7) / 15` |
| `BAKED_QUAD_INDEX_OFFSET = 20` | `w5` byte offset |
| `RGB_BYTE_OFFSET = 5`, `BRIGHTNESS_BYTE_OFFSET = 8`, `LIGHTMAP_BYTE_OFFSET = 12` | face attribute offsets; byte +4 is ignored |
| `PALETTE_UV_OFFSET = 12`, `PALETTE_CORNER_DATA_BYTES = 20` | baked-corner UV offset and meaningful prefix; +20..32 is padding |
| `SECTION_RANGE_LO/HI = -1.0/17.0`, `MIN_IN_RANGE_FRACTION = 0.99` | sanity gate |
| `face_capacity(len) -> usize` | `len / 32`; upper bound, **not** a face count |
| `PackedFace::from_bytes(&[u8; 32])`, `from_words([u32; 8])` | record; raw accessors `pos_packed`, `base_position`, `colour`, `brightness`, `light`, `baked_quad_index`, `reserved`, `is_face_record(capacity)` stay backwards compatible |
| `PackedFace::{rgb, rgb_unorm, brightness_per_corner, brightness_unorm, lightmap, lightmap_unorm}` | typed attributes: RGB bytes +5..7, four brightness bytes, four 16-bit light words, plus shader-normalized helpers |
| `PackedFace::decode(&BakedPalette) -> Result<Face, DecodeError>` | one face against the palette, including typed attributes and geometric normal |
| `Face` fields | `base`, `baked_quad_index`, `corners`, `rgb: [u8; 3]`, `brightness: [u8; 4]`, `lightmap: [u16; 4]`, `uvs: [[f32; 2]; 4]`, `normal: [f32; 3]`; methods `indices`, `rgb_unorm`, `brightness_unorm`, `lightmap_unorm` |
| `BakedPalette::new(&[u8])`, `len`, `is_empty`, `bytes`, `get(index) -> Option<BakedQuad>` | borrowed palette view; partial entries ignored |
| `BakedQuad` | `corners: [[f32; 3]; 4]`, `uvs: [[f32; 2]; 4]`, and `uv(corner) -> Option<[f32; 2]>` |
| `decode_face(&[u8; 32], &BakedPalette) -> Result<Face, DecodeError>` | task-level convenience wrapper |
| `scan_face_count(&[u8]) -> Result<usize, DecodeError>` | validated face count when the stream fully decodes; otherwise the syntactic hint (may over-count on malformed streams or ambiguous palette padding) |
| `decode_section(&[u8]) -> Result<DecodedSection, DecodeError>` | full stream with validated face-count fallback: positions, indices, per-face attributes, bounds, in-range fraction |
| `decode_section_with_face_count(&[u8], usize) -> Result<DecodedSection, DecodeError>` | explicit metadata face count; does not use the padding-sensitive scan |
| `DecodedSection::{vertex_count, triangle_count, flat_positions, flat_positions_into}` | BLAS feed helpers |
| `DecodedSection` attribute fields | `rgb: Vec<[u8; 3]>`, `brightness: Vec<[u8; 4]>`, `lightmap: Vec<[u16; 4]>`, `uvs: Vec<[[f32; 2]; 4]>`, `normals: Vec<[f32; 3]>`, all parallel to `faces` |
| `DecodeError::{TooShort, InvalidFaceCount, NoFaceRecords, NoBakedPalette, BakedIndexOutOfRange, InsufficientInRange}` | typed replacements for the oracle's five `return false` points plus explicit-count bounds, with the numbers a diagnostics line needs |

The module is `#![forbid(unsafe_code)]`; little-endian reads use `from_le_bytes`, no casts through
`u8`/`f32` pointers.

## 5. Tests and evidence

```powershell
cargo test -p redstone-rt --manifest-path renderer/Cargo.toml
cargo clippy -p redstone-rt --all-targets --manifest-path renderer/Cargo.toml -- -D warnings
```

Fourteen deterministic library tests (no proptest dependency; a fixed-seed xorshift covers generated and
arbitrary input):

| Test | What it pins |
|---|---|
| `constants_match_the_264_oracle` | 32/128/4/6, bias 7, quantum 15, attribute/UV offsets, `0x00FF_FFFF`, `[-1,17]`, 0.99 |
| `base_position_decode_is_exact` | `(byte-7)/15` bit patterns incl. unsigned byte 172 → 11.0 and 255 → 248/15; `face_capacity(1696) == 53` |
| `synthetic_face_decodes_exact_vectors` | every raw and typed word field, all four expanded corners, and the computed normal from constructed bytes |
| `captured_section_decodes_like_the_cpp_oracle` | the real capture, below |
| `captured_section_exposes_exact_shader_attributes` | fixture goldens: face 0 RGB/brightness/lightmap, quad 0 UVs, all six block-face normals, palette `uv(corner)` bounds, and `PackedFace`/`Face` normalized helpers |
| `ignored_padding_bytes_do_not_change_the_decode` | fills face +4/+24..31 and palette +20..31 with `0x00`, `0xAA`, `0xFF`; `DecodedSection` is identical via both `decode_section` and explicit count. `0x00` makes the private raw scan return 31 while validated `scan_face_count` and `decode_section` return 29 |
| `explicit_face_count_validates_bounds_and_palette_indices` | explicit 29 matches scanned decode; 0 and capacity+1 are `InvalidFaceCount`; empty/short inputs keep typed errors; explicit 31 on zero-padded bytes rejects `BakedIndexOutOfRange` (5 quads, index 5) while the validated scan still says 29 |
| `computed_normals_follow_winding_and_degenerates_are_zero` | non-axis-aligned parallelogram exact normalized normal, reversed winding flips it, collinear corners yield `[0,0,0]` |
| `old_float3_interpretation_is_the_regression` | decoded Y ∈ [0,1]; the same bytes as float3 have 5 non-finite components and max \|v\| ≈ 2.85e35 (matches the archived log) |
| `face_scan_and_typed_rejections` | 0/31 B, all-`0xFF`, top-byte-set record, index-at-capacity, face-only, 127 B partial palette, `bakedQuadIndex == palette.len()`, out-of-range palette → typed errors |
| `trailing_partial_palette_is_ignored_like_the_oracle` | 64 B appended after the palette decode identically |
| `range_gate_is_a_fraction_like_the_oracle` | 115/116 in-range corners passes (0.9914), 114/116 rejects; a successful section may contain a sub-1 % out-of-range corner exactly like the oracle |
| `generated_sections_decode_and_keep_offsets_bounded` | 128 generated sections: base + offset ∈ `[-1,17]`, offset ∈ ±0.25, full index/bounds/flatten invariants |
| `arbitrary_bytes_never_panic` | 512 random buffers: Ok or typed Err, and any Ok obeys the same invariants |

**Captured fixture.** The C++ oracle dumps the first section to `rt-section-raw.bin` (repo root in this
checkout, `dx12_rt_scene.cpp:1204`); the capture used by the test is 1696 B,
SHA-256 `2dfe311279bb42f0630ab5c3dbb78e08f299f2abec7f5be50740c51d2f330328`, and is embedded as hex in
the test module because the artifact itself is a runtime file, not a committed fixture. It decodes to:

```
bytes=1696  face_capacity=53  faces=29  baked_quads=6
vertices=116  indices=174  triangles=58  in_range=1.0
bounds lo=(0, 0, 11)  hi=(3, 1, 14)
face0 rgb=(0x77, 0xab, 0x2f)  brightness=[0x33, 0x66, 0x66, 0x33]
face0 lightmap=[0xe47c, 0xec70, 0xec60, 0xe45c]  normal=(0, -1, 0)
quad0 uvs=(61/64, 17/64), (61/64, 35/128), (123/128, 35/128), (123/128, 17/64)
```

These are the archived oracle numbers (`javaVerts=53 faces=29 verts=116 idx=174 inRange=1.00`,
`bounds lo=(0.00,0.00,11.00) hi=(3.00,1.00,14.00)`), and the first six faces are the six faces of block
`(1,0,11)` using palette entries 0..5. The test asserts their corner values as exact `f32` bit patterns,
not epsilons, and pins their six outward normals (`-Y, +Y, -Z, +Z, -X, +X`). The attribute goldens were
independently decoded from the embedded bytes and match the 26.4 `terrain.vsh` byte extraction.

Scope of evidence: this is a **unit-tier** result (oracle-equivalent decode on the captured bytes). No
client/GPU run was performed for this leaf; the in-engine proof remains the load-bearing evidence in
`docs/archive/RT-TLAS-VERTEX-DECODE-2026-12-09.md`.

## 6. Extending for a Minecraft format bump

Every MC bump gets the same treatment; do not silently "fix" a mismatch.

1. **Check the client contract first.** `javap`/decompile the new `ChunkSectionLayer`: is
   `vertexBufferFaceSize()` still 32 and `vertexBufferBakedFaceSize()` still 128? Read `terrain.vsh`
   (`assets/minecraft/shaders/core/terrain.vsh`) and its `unpackPosition()` for the quantum/bias.
2. **Capture one section** by running the frozen C++ client once; `rt-section-raw.bin` is written before
   any D3D call. Record its SHA-256 and decode it independently before changing code.
3. **Update the typed constants, not a magic slice:** `FACE_STRIDE`, `BAKED_QUAD_STRIDE`,
   `POSITION_BIAS/QUANTUM`, `BAKED_QUAD_INDEX_OFFSET`, the attribute/UV offsets, and the accessors in
   `PackedFace`/`BakedQuad`.
4. **If the palette disappears or moves** (the TRANSLUCENT layer already carries faces only), keep the
   "reject, never approximate" rule and splice the cached palette exactly as `rtUpdateSection` does
   (`dx12_rt_scene.cpp:1081-1115`). Do not add a base-only fallback.
5. **If bits 24..31 become used in `posPacked`**, pass the compile-time face count to
   `decode_section_with_face_count` instead of `decode_section`; the legacy raw scan behind
   `scan_face_count` is only a hint and still assumes the palette does not look face-like. Change this API
   deliberately and update the tests and this doc.
6. **Replace the embedded fixture and exact vectors**, re-run the full suite, and add the new SHA-256 here
   and in the commit message. Keep the range gate in sync if the section size changes.
7. **Re-run the W4 gates, not just the decoder tests.** The decoder can be perfect and the scene still
   wrong; the acceptance evidence remains `tlasFail=0`, the `rt-shadow geometry #1` line with sane
   bounds, and the raw-mask/penumbra numbers in `PORTING-MANIFEST-rt.md` §11. Attribute consumers also
   need their own end-to-end check (P-020b+); decoding the fields correctly does not prove the shader
   interpolates or samples them.

## 7. Unknowns and deliberate omissions

* `w1`/`w2`/`w3`/`w4` remain available **raw** for the oracle-compatible API, but their 26.4 channel layout
  is now pinned by the typed accessors against `SectionBufferBuilder.addQuad` and `terrain.vsh`. Byte +4
  is not colour and is never read.
* Palette corner +12..20 are the real atlas UV `float2`; +20..31 are unwritten padding. UV orientation and
  scale are passed through verbatim (no flip, no atlas-rect resampling); sprite identity, tint index, light
  emission and alpha are not present in this stream and require the compile sidecar (P-020c).
* The bias `7` and quantum `15` are format constants pinned by the frozen oracle, the 26.4 `terrain.vsh`
  `unpackPosition()` and the captured bytes.
* `normal` is a **geometric** normal computed from the four decoded corners, not a vanilla face-direction
  or normal-map field (neither exists in the stream). It follows quad corner winding via Newell's method;
  a degenerate/non-finite quad produces `[0.0; 3]`. DXR culling is still disabled, so the BLAS does not
  depend on it.
* The raw legacy scan is still the oracle's heuristic. `decode_section` and `scan_face_count` harden it for
  the real padding case (zero-offset palette corners with small garbage at +20) by validating candidate
  counts and only dropping `posPacked == 0` records; they cannot resolve every adversarial ambiguity,
  which is why `decode_section_with_face_count` exists for compile metadata.
* The in-range check is a **fraction**, not a guarantee: up to 1 % of a successful section's corners may
  still be outside `[-1,17]` (or NaN/infinite) exactly as in the oracle. The gate catches a wrong
  interpretation, not a single corrupt corner; a future BLAS path may want to filter per corner, but that
  would be a new contract, not part of this port.
