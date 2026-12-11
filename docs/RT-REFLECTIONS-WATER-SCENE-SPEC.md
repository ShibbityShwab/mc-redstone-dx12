# RT water reflections: water-scene (water BLAS) spec — 2026-12-11

Status: **format partially resolved, implementation blocked on the baked-quad palette (see addendum).**
`rtx_reflections` currently has a complete trace pass but skips because vanilla 26.4 never binds a global
water mask (its `water_mask` target is fed only by the boat/feature water-mask phase). This document is the
plan to replace the mask with our own water geometry.

## ADDENDUM (same day, after the first water-scene attempt): the stream is PER-FACE, not per-vertex

The per-vertex hypothesis below was **disproved** by building a water BLAS from the decoded positions and
tracing a fixed ray through it. The first water triangle decoded as:

```
[rt-water] tri0 idx=(56,57,58) p0=(4.00,14.00,6.00) p1=(4.00,14.00,6.00) p2=(5.00,14.00,6.00)
[rt-water] section pos=(1,3,-18) verts=376 tris=188 lo=(-0.47,-0.47,-0.47) hi=(15.00,14.00,15.00)
```

p0 == p1: the two indexed records share the same packed position and differ only in the word at offset 20
(0 vs 1) — the **bakedQuadIndex** field of the face-record format, exactly like SOLID. The translucent
stream is a **face stream** (base position + colour/light + baked-quad index), and the index buffer indexes
faces (the GPU expands each face to a quad from the section's baked-quad palette). The palette bytes are
not in the captured buffer, but the palette is a property of the section's quad orientations and is shared
with the SOLID layer for the same section.

Consequence for the implementation: the water decoder must **reuse the section's baked-quad palette** (e.g.,
store `bytes[faces*32 .. end]` when the SOLID section is decoded, key it by section node, and for the
translucent upload build `faceBytes + paletteBytes` before calling `decodePackedTerrain`). The per-vertex
decoder and the rest of the water-scene WIP were reverted; nothing from that attempt is in the tree.

## Format facts (measured, round 82)

The section hook receives TRANSLUCENT sections (`skip(layer)=1009`/30 s). One-shot probe:

```
RT translucent probe: faceRecordBytes=32 bakedFaceBytes=128 packedBytes=16640
  draw=true indexCount=3072 indexType=SHORT customIndex=true
  records=520 decoded=256 bbox=[-0.47..16.53, -0.47..16.53, -0.47..16.53] inRange=256
  idxFirst=0 1 2 2 3 0 4 5 6 6 7 4 128 129 130 130 131 128 132 133 134 134 135 132
RT solid probe (layout reference): layer=CUTOUT records=52 decoded=52
  bbox=[-0.47..16.53, -0.47..16.53, -0.47..16.53] inRange=52 idxFirst=
```

Interpretation (kept for the record; see the addendum for the correction):

* 32-byte records with the SOLID base-position encoding; the buffer ends at `records*32` (no palette in the
  captured slice; the palette lives in the SOLID layer's buffer for the same section).
* The index stream is triangle pairs per face (`0 1 2 / 2 3 0`) that re-base every 128 entries.
* **No new position encoding is needed**, but the decoder must supply the section palette.

## Design (updated)

Java (`Dx12RtScene`):

* `uploadSection(node, layer, mesh, vb, ib)`: when `layer == TRANSLUCENT` **and** `waterSceneEnabled`
  (set by the driver when `rtx_reflections=1`), call a new
  `dx12RtUpdateWaterSection(node, sectionPos, vb, faceRecordBytes, faceCount, ib, indexCount, indexType)`.
  For the palette, the Java side does **not** have it either; the native side keys it by node from the
  SOLID upload (see below).
* `removeSection`/`clear` already exist and must clear the water scene too.

Native (`dx12_rt_scene.cpp`):

* Keep a `std::unordered_map<long long, std::vector<uint8_t>> gSectionPalette` filled when a SOLID/CUTOUT
  section is decoded (`decodePackedTerrain` already knows the face count; the palette is the tail bytes).
  The water decode concatenates the translucent face bytes with the palette for the same node and calls
  `decodePackedTerrain`. If the palette is not known yet (translucent arrived first), skip and log; the
  section is re-uploaded when the mesh rebuilds.
* Water sections go into the existing section map (layer 2) with a per-slot water BLAS + TLAS, exactly as
  prototyped: `buildWaterTlas` filters `layer == 2`, the main TLAS filters them out (water must not occlude
  sun/radiance), and the reflection pass traces a primary ray against the water TLAS (`t2`), then the
  reflection ray against `t1`.
* The prototype in this session (reverted) already proved the plumbing: water sections reach native
  (`first water TLAS: sections=5 tris=1076 instances=5 firstT=(16.0,48.0,-288.0)`), the water TLAS is
  created, and the reflection dispatch runs (`first dispatch ok ... waterSlot=0`). The only missing piece
  was correct triangle expansion, which is the palette issue above.

Reflection pass (`rt_reflections.hlsl`): unchanged from the reverted state until the geometry is valid —
the current tree still has the mask-based variant (gated, inert).

## Acceptance

1. Mechanism: `[rt-water] first water TLAS: sections=N tris=M` with **non-degenerate** triangles, then
   `[rt-reflection] first dispatch ok`, and band stats with coverage that tracks the water area.
2. Effect: coverage in the lower half of the frame at the water pose; two-frame consistency.
3. No regression: gate PASS with `rtx_reflections=0`; the shipped path must stay byte-identical.

## Known limitations for phase 1

* All translucent geometry (water, glass, ice) is traced as water until a sprite/UV classification exists.
* Flat water normal; no ripple normal map (`_n` LabPBR later).
* Water geometry is not in the shadow/radiance TLAS (correct).

